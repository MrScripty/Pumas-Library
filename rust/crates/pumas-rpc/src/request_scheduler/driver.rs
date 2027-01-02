//! The one task that carries out what the rules decide. While nobody waits it
//! does nothing but sleep.

use super::plan::{self, request_of, takes_whole_profile, without_leave};
use super::reads::Of;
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
    Decision, LoadOutcome, LoadPlan, LoadedModel, Memory, Millis, Needs, Observation, Scheduler,
    ServingKey, UnloadOutcome, UnloadReason, Who,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// How long to wait for what is served, or the free memory. Both are read in a
/// moment.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// How long the check before an unload may take on a drive that is slow. Nothing
/// else is loaded meanwhile.
const CHECK_LIMIT: Duration = Duration::from_secs(30);

/// How often to ask whether the models that requests wait for can still be
/// loaded. Nobody tells of a drive that goes away.
const CHECK_EVERY: Millis = 5_000;

/// How long a question about a model's files may take, before the model is left
/// aside until the answer. A drive answers in a moment.
pub(super) const SILENT_AFTER: Duration = Duration::from_secs(2);

/// What is asked about the models that requests wait for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Question {
    /// Whether it can be loaded still.
    Loadable(ServingKey),
    /// Whether there is another way for it, since another model took the runtime
    /// profile that Pumas chose.
    Elsewhere(ServingKey),
}

impl Question {
    fn key(&self) -> &ServingKey {
        match self {
            Self::Loadable(key) | Self::Elsewhere(key) => key,
        }
    }
}

pub(super) enum Reply {
    /// Why it cannot be loaded any more.
    Loadable(Option<String>),
    Elsewhere(Option<Box<(LoadPlan, ServeModelRequest)>>),
}

struct Open {
    asked: Millis,
    /// There was no answer in time.
    is_silent: bool,
}

/// The questions that wait for an answer, and what is answered. The driver never
/// waits for one: a drive can hang.
#[derive(Default)]
pub(super) struct Questions {
    pub(super) running: JoinSet<(Question, u64, Reply)>,
    /// One is not asked again before its answer.
    open: BTreeMap<Question, Open>,
    /// Those that were answered since what is loaded changed last.
    answered: BTreeSet<Question>,
    round: u64,
    /// When to ask all of them again.
    pub(super) next: Millis,
}

impl Questions {
    fn ask(
        &mut self,
        now: Millis,
        question: Question,
        reply: impl Future<Output = Reply> + Send + 'static,
    ) {
        if self.open.contains_key(&question) {
            return;
        }
        let (asked, is_silent) = (now, false);
        self.open
            .insert(question.clone(), Open { asked, is_silent });
        let round = self.round;
        self.running
            .spawn(async move { (question, round, reply.await) });
    }

    /// Ask what is not known, or not any more, and tell the rules which models
    /// have to wait for that.
    pub(super) fn go_on(&mut self, scheduler: &RequestScheduler, state: &Arc<AppState>) {
        let now = scheduler.now();
        let mut guard = scheduler.core();
        let core = &mut *guard;
        if self.round != core.round {
            self.round = core.round;
            self.answered.clear();
        }
        let again = now >= self.next;
        if again {
            self.next = now + CHECK_EVERY;
        }
        let mut asked = BTreeSet::new();
        for id in core.rules.crowded_out() {
            let waiter = core.waiters.get(&id).filter(|it| it.profile_is_free);
            let Some(waiter) = waiter else { continue };
            let question = Question::Elsewhere(waiter.key.clone());
            let is_new = !self.answered.contains(&question);
            if is_new {
                asked.insert(waiter.key.clone());
            }
            if is_new || again {
                let (state, model) = (state.clone(), waiter.key.model.clone());
                self.ask(now, question, async move {
                    let plan = plan::elsewhere(&state.request_scheduler, &state, &model);
                    let plan = known("another way to load a model", plan.await);
                    Reply::Elsewhere(plan.flatten().map(Box::new))
                });
            }
        }
        for key in core.rules.still_to_load() {
            let mut waiters = core.waiters.values();
            let Some(waiter) = waiters.find(|waiter| waiter.key == key) else {
                continue;
            };
            let question = Question::Loadable(key.clone());
            let is_new = !self.answered.contains(&question);
            // It is asked for before that unload anyway, one after the other.
            let is_asked = core.unloading.as_ref().is_some_and(
                |(_, reason)| matches!(reason, UnloadReason::MakesRoomFor(next) if *next == key),
            );
            if is_new {
                asked.insert(key);
            }
            if is_new || again && !is_asked {
                let (state, start) = (state.clone(), waiter.start.clone());
                self.ask(now, question, async move {
                    let reason = plan::not_loadable(&state, &start).await;
                    Reply::Loadable(known("whether a model can be loaded", reason).flatten())
                });
            }
        }
        let mut silent = BTreeSet::new();
        for (question, open) in &mut self.open {
            open.is_silent |= now >= open.asked + SILENT_AFTER.as_millis() as Millis;
            if open.is_silent {
                silent.insert(question.key().clone());
            }
        }
        core.rules.set_unanswered(&asked - &silent, silent);
    }

    /// When to go on if nothing happens before.
    fn wake_at(&self, scheduler: &RequestScheduler) -> Option<Millis> {
        let still = scheduler.core().rules.still_to_load();
        let open = self.open.values().filter(|open| !open.is_silent);
        open.map(|open| open.asked + SILENT_AFTER.as_millis() as Millis)
            .chain((!still.is_empty()).then_some(self.next))
            .min()
    }

    /// What was said of this model before a check that got no answer counts no more.
    fn ask_anew(&mut self, key: &ServingKey) {
        self.answered.remove(&Question::Loadable(key.clone()));
    }

    /// Take in an answer, unless what is loaded changed since it was asked. Then
    /// it is asked anew.
    pub(super) fn answered(
        &mut self,
        state: &AppState,
        scheduler: &RequestScheduler,
        reply: (Question, u64, Reply),
    ) {
        let (question, round, reply) = reply;
        self.open.remove(&question);
        let mut core = scheduler.core();
        if round != core.round {
            return;
        }
        match (&question, reply) {
            (Question::Loadable(key), Reply::Loadable(Some(reason))) => {
                let decisions = core.rules.cannot_load(key, reason);
                core.carry_out(decisions);
            }
            (Question::Elsewhere(key), Reply::Elsewhere(Some(found))) => {
                let (plan, start) = *found;
                // With no free profile, the one that is taken is the answer again.
                let is_another = plan.key != *key;
                let mut moved = false;
                for id in core.rules.crowded_out() {
                    let waiter = core.waiters.get_mut(&id).filter(|waiter| {
                        waiter.key == *key
                            && waiter.profile_is_free
                            && plan::answers(state, &start, waiter.endpoint)
                    });
                    if let Some(waiter) = waiter {
                        waiter.key = plan.key.clone();
                        waiter.start = start.clone();
                        core.rules.plan_again(id, plan.clone());
                        moved |= is_another;
                    }
                }
                // Who comes for the same after these is asked for as well.
                if moved {
                    return;
                }
            }
            _ => {}
        }
        self.answered.insert(question);
    }
}

/// What was read. That it cannot be read is no reason to refuse anybody.
fn known<T>(what: &str, read: pumas_library::Result<T>) -> Option<T> {
    read.map_err(|error| tracing::warn!(%error, "The scheduler cannot read {what}"))
        .ok()
}

/// What a loaded model holds that somebody else started, once that is read.
pub(super) struct Holds {
    start: ServeModelRequest,
    asked: Millis,
    needs: Option<Needs>,
    /// When to read it again, because it could not be read.
    again: Option<Millis>,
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
    let mut questions = Questions::default();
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
                    seen = decide(&scheduler, &state, &mut work, &mut questions) => seen,
                };
                let ask_at = questions.wake_at(&scheduler);
                let wake = scheduler.core().rules.wake_at();
                let wake = wake.into_iter().chain(ask_at).min();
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
            Some(reply) = questions.running.join_next() => {
                match reply {
                    Ok(reply) => questions.answered(&state, &scheduler, reply),
                    Err(error) => {
                        tracing::warn!(%error, "A question of the scheduler broke off");
                        // Which one is not told, so all are asked again.
                        questions.open.clear();
                    }
                }
            }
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
                            if let (UnloadOutcome::Withdrawn, Some((_, UnloadReason::MakesRoomFor(next)))) =
                                (&outcome, &core.unloading)
                            {
                                questions.ask_anew(next);
                            }
                            core.unload_ended(&outcome);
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
    questions: &mut Questions,
) -> bool {
    let policy = state.api.access_policy().ok();
    loop {
        // Each time: reading the memory takes a moment, in which somebody may
        // have started a model.
        let seen = observe(scheduler, state).await;
        if seen {
            questions.go_on(scheduler, state);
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

/// The memory that is free at this moment.
pub(super) async fn free_memory(state: &AppState) -> Memory {
    #[cfg(test)]
    if let Some(memory) = super::lock(&state.request_scheduler.0.memory).as_ref() {
        return memory();
    }
    let reads = state.request_scheduler.reads();
    if reads.hangs(&Of::Memory, READ_LIMIT) {
        return Memory::default();
    }
    let api = state.api.clone();
    let sample = reads.read(Of::Memory, async move { api.sample_free_memory().await });
    let free = in_time("the free memory", sample).await;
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
    let loaded = observed.loaded.iter().map(|model| model.key.clone());
    let loaded: BTreeSet<_> = loaded.collect();
    if core.loaded != loaded {
        core.holds.retain(|key, _| loaded.contains(key));
        core.loaded = loaded;
        core.round += 1;
    }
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
    let until = tokio::time::Instant::now() + SILENT_AFTER;
    loop {
        let ended = scheduler.core().ended;
        let measured = scheduler.0.measured.notified();
        let look = look(scheduler, state).await;
        if look.as_ref().is_some_and(|look| look.observed.measuring)
            && tokio::time::timeout_at(until, measured).await.is_ok()
        {
            continue;
        }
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
        // One that waits for its requests gives nothing back yet.
        let leaves = model.load_state == ServedModelLoadState::Unloading
            && served.unloads.iter().any(|unload| {
                unload.waits_for > 0
                    && unload.model_id == model.model_id
                    && unload.profile_id == model.profile_id
            });
        match model.load_state {
            _ if uncertain || outcome_unknown(model) => {
                // Stopping the profile settled it.
                if !observed.stopped.contains(&key.profile) {
                    observed.uncertain.push(key);
                }
            }
            ServedModelLoadState::Unloading if !leaves => observed.unloading.push(key),
            ServedModelLoadState::Loaded | ServedModelLoadState::Unloading => {
                observed.loaded.push(LoadedModel {
                    takes_whole_profile: takes_whole_profile(
                        &state.provider_registry,
                        &profiles,
                        model.provider,
                        &model.profile_id,
                    ),
                    // Of interest only for one that goes or may be unloaded.
                    holds: match leaves || scheduler.may_unload(&key) {
                        true => {
                            let start = request_of(model, None);
                            let holds = scheduler.what_it_holds(state, &key, start);
                            observed.measuring |= holds.is_none();
                            holds.unwrap_or_default()
                        }
                        false => Needs::default(),
                    },
                    leaves,
                    key,
                })
            }
            ServedModelLoadState::Requested | ServedModelLoadState::Loading => {
                observed.loading.push(key)
            }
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
        // A slow drive may take several reads that long, one after the other.
        let of = Of::Model(next.model_id.clone());
        let hangs = async {
            while !state.request_scheduler.reads().hangs(&of, READ_LIMIT) {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        let reason = tokio::select! {
            reason = plan::not_loadable(state, next) => reason,
            _ = hangs => return UnloadOutcome::Withdrawn,
            _ = tokio::time::sleep(CHECK_LIMIT) => return UnloadOutcome::Withdrawn,
        };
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
        force: false,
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
    let busy = answer.as_ref().is_ok_and(|answer| answer.busy);
    let answer =
        answer.and_then(|answer| Ok(serde_json::from_value::<UnserveModelResponse>(answer.told)?));
    // Its runtime can also have begun to load it again.
    let rows = state.api.get_serving_status().await;
    let there = rows.map_or(true, |rows| {
        rows.snapshot.served_models.iter().any(|row| {
            use ServedModelLoadState::{Loaded, Loading, Unloading};
            key_of(row) == *key && matches!(row.load_state, Loaded | Loading | Unloading)
        })
    });
    how_it_ended(answer, busy, there)
}

/// `there`: the list still has the model.
fn how_it_ended(
    answer: pumas_library::Result<UnserveModelResponse>,
    busy: bool,
    there: bool,
) -> UnloadOutcome {
    if !there || answer.as_ref().is_ok_and(|answer| answer.unloaded) {
        return UnloadOutcome::Unloaded;
    }
    if busy {
        return UnloadOutcome::InUse;
    }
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
    let loaded = matches!(&response, Ok(told) if told.loaded && told.load_error.is_none());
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
        // Somebody may have it unloaded already. That is not how its load ended,
        // and its runtime can keep it after all.
        _ if loaded => LoadOutcome::Loaded,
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

    /// What a loaded model holds. It is read once for as long as the model is
    /// served, and nobody waits here: None until it is known. When that takes too
    /// long, it counts as unknown.
    fn what_it_holds(
        &self,
        state: &AppState,
        key: &ServingKey,
        start: ServeModelRequest,
    ) -> Option<Needs> {
        let now = self.now();
        let mut core = self.core();
        let known = core.holds.get_mut(key);
        let needs = match known.filter(|holds| holds.start == start) {
            // What was said for want of an answer counts until there is one.
            Some(holds) if holds.again.is_some_and(|again| now >= again) => {
                holds.again = None;
                holds.needs
            }
            Some(holds) => {
                let gives_up = now >= holds.asked + READ_LIMIT.as_millis() as Millis;
                return holds.needs.or(gives_up.then(Needs::default));
            }
            None => {
                let holds = Holds {
                    start: start.clone(),
                    asked: now,
                    needs: None,
                    again: None,
                };
                core.holds.insert(key.clone(), holds);
                None
            }
        };
        drop(core);
        let (scheduler, api, key) = (self.clone(), state.api.clone(), key.clone());
        tokio::spawn(async move {
            let needs = plan::read_needs(&scheduler, &api, &start).await;
            let again = needs.is_none().then(|| scheduler.now() + CHECK_EVERY);
            let mut core = scheduler.core();
            let holds = core.holds.get_mut(&key);
            if let Some(holds) = holds.filter(|holds| holds.start == start) {
                holds.needs = Some(needs.unwrap_or_default());
                holds.again = again;
            }
            drop(core);
            scheduler.0.measured.notify_waiters();
            scheduler.0.changed.notify_one();
        });
        needs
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
                        let priority = waiter.priority;
                        let _ = waiter.answer.send(Answer::Admitted {
                            loaded,
                            serving,
                            priority,
                        });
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

#[cfg(test)]
mod unload_tests {
    use super::*;

    /// What the runtime says counts, unless the model is gone from the list.
    #[test]
    fn a_model_that_is_loaded_again_was_not_unloaded() {
        let answer = |unloaded, error: Option<&str>| {
            Ok(UnserveModelResponse {
                success: true,
                error: error.map(str::to_owned),
                unloaded,
                force_also_stops: Vec::new(),
                snapshot: None,
            })
        };
        let ends = how_it_ended;
        assert!(matches!(
            ends(answer(true, None), false, true),
            UnloadOutcome::Unloaded
        ));
        assert!(matches!(
            ends(answer(false, None), false, false),
            UnloadOutcome::Unloaded
        ));
        assert!(matches!(
            ends(answer(false, None), true, true),
            UnloadOutcome::InUse
        ));
        let stays = ends(answer(false, Some("it stays")), false, true);
        assert!(matches!(stays, UnloadOutcome::Failed(reason) if reason == "it stays"));
    }
}
