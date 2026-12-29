//! The request scheduler (ADR 0021): a request for a local model that is not
//! loaded waits while Pumas loads it.
//!
//! The rules are in `pumas-scheduler`. This is the place where a request waits
//! ([`RequestScheduler::wait`]) and the one driver ([`drive`]) that observes
//! what is served, asks the rules, and loads through the serving manager. It is
//! off until the owner turns it on; then every request is matched as before,
//! and only one that would be refused because its model is not loaded comes
//! here.

mod driver;
mod plan;
mod routes;
mod settings;
mod slot;
#[cfg(test)]
mod tests;

pub(crate) use driver::drive;
pub(crate) use plan::{unloaded_models, Asked, UnloadedModel};
pub(crate) use routes::{handle_cancel, handle_status};
pub(crate) use slot::{
    FromNetwork, Hints, Slot, LOADED_HEADER, LOAD_HEADER, MAX_WAIT_HEADER, WAITED_HEADER,
};

use crate::access::Caller;
use crate::contract::model_operations::ErrorCode;
use crate::contract::{
    LoadingModel, ModelRun, RequestSchedulerSettings, RequestSchedulerState, RunningModel,
    SchedulerQueue, WaitingRequest,
};
use crate::handlers::{ask_router, RouterWord};
use crate::provider_clients::LlamaModelState;
use crate::saved_file::SavedFile;
use crate::server::AppState;
use plan::{Load, Planned};
use pumas_library::access::{AccessPolicy, ModelRef, OperationName, Principal};
use pumas_library::models::{
    ModelServeErrorCode, ServeModelRequest, ServedModelLoadState, ServedModelStatus,
};
use pumas_library::OpenAiGatewayEndpoint;
use pumas_scheduler::{
    Millis, Needs, Refusal, RefusalCode, Request, RequestId, Scheduler, ServingKey, WaitingFor, Who,
};
use settings::{Runs, Settings};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::{oneshot, Notify};
use tokio::time::Instant;

/// Why a request the scheduler took does not run, for its caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduleRefusal {
    pub(crate) code: ErrorCode,
    pub(crate) reason: String,
    /// When asking again can help.
    pub(crate) retry_after: Option<Millis>,
}

impl ScheduleRefusal {
    fn new(code: ErrorCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
            retry_after: None,
        }
    }
}

/// What became of a request whose model is not served.
pub(crate) enum Waited {
    /// It is not for the scheduler: the answer is the same as without it.
    NotScheduled,
    /// Its model is loaded now.
    Admitted,
    Refused(ScheduleRefusal),
}

/// How a wait ends.
#[derive(Debug)]
enum Answer {
    /// Whether the scheduler loaded the model for it.
    Admitted {
        loaded: bool,
        serving: ServingKey,
    },
    Refused(Refusal),
    /// It lost the permission it had when it began to wait.
    Denied(String),
    Cancelled(&'static str),
}

/// What is kept of a waiting request beside the rules.
struct Waiter {
    who: Who,
    /// The names of what it wants the model for.
    operation: Vec<OperationName>,
    group: Option<String>,
    /// How to start its model.
    key: ServingKey,
    start: ServeModelRequest,
    /// Pumas chose the runtime profile, so it can choose another.
    profile_is_free: bool,
    endpoint: Option<OpenAiGatewayEndpoint>,
    /// The scheduler loaded its model while it waited.
    loaded: bool,
    answer: oneshot::Sender<Answer>,
}

struct Core {
    rules: Scheduler,
    waiters: HashMap<RequestId, Waiter>,
    /// The model the driver loads now.
    loading: Option<ServingKey>,
    /// The process of each runtime profile when it was last looked at.
    processes: HashMap<String, u32>,
    /// The process that a load with an unknown outcome was left in.
    left_unknown: HashMap<String, u32>,
    /// The keys that may have models loaded, while scheduling is on.
    may_load: Option<BTreeSet<String>>,
    /// Pumas is quitting: nobody waits any more.
    closed: bool,
}

struct Inner {
    core: Mutex<Core>,
    settings: Mutex<SavedFile<Settings>>,
    runs: Mutex<SavedFile<Runs>>,
    /// The driver has something to do.
    changed: Notify,
    began: Instant,
}

#[derive(Clone)]
pub(crate) struct RequestScheduler(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a load of it ended without anyone knowing how.
pub(crate) fn outcome_unknown(model: &ServedModelStatus) -> bool {
    model.load_state == ServedModelLoadState::Failed
        && model
            .last_error
            .as_ref()
            .is_some_and(|error| error.code == ModelServeErrorCode::Unknown)
}

fn key_of(model: &ServedModelStatus) -> ServingKey {
    ServingKey::new(&model.model_id, model.profile_id.as_str())
}

/// The rules' name for a caller whose requests may wait.
fn who(caller: &Caller) -> Option<Who> {
    match caller.principal() {
        Principal::Owner => Some(Who::Owner),
        Principal::EndpointKey(id) => Some(Who::Key(id.clone())),
        _ => None,
    }
}

fn principal(who: &Who) -> Principal {
    match who {
        Who::Owner => Principal::Owner,
        Who::Key(id) => Principal::EndpointKey(id.clone()),
    }
}

/// A failure's own words, as this caller may see them.
fn told(caller: &Caller, reason: &str) -> String {
    match caller.is_owner() {
        true => crate::public_text::public_reason(reason),
        false => crate::public_text::engine_reason_for_others(reason),
    }
}

/// A refusal as this caller may see it: it is told of no model that it was not
/// granted.
fn refusal_for(
    caller: &Caller,
    policy: Option<&AccessPolicy>,
    refusal: Refusal,
) -> ScheduleRefusal {
    let code = match refusal.code {
        RefusalCode::QueueFull => ErrorCode::QueueFull,
        RefusalCode::WaitExpired => ErrorCode::WaitExpired,
        RefusalCode::ModelDoesNotFit => ErrorCode::ModelDoesNotFit,
        RefusalCode::LoadFailed => ErrorCode::LoadFailed,
        RefusalCode::LoadOutcomeUnknown => ErrorCode::LoadOutcomeUnknown,
    };
    let sees = |model: &str| sees(caller, policy, model);
    ScheduleRefusal {
        code,
        reason: refusal.why.text(sees, |reason| told(caller, reason)),
        retry_after: refusal.retry_after,
    }
}

fn sees(caller: &Caller, policy: Option<&AccessPolicy>, model: &str) -> bool {
    caller.is_owner() || policy.is_some_and(|policy| caller.decide(policy, model, &[]).is_allowed())
}

impl RequestScheduler {
    pub(crate) fn open(metadata_dir: &Path) -> Self {
        let settings = SavedFile::<Settings>::open(metadata_dir);
        let runs = SavedFile::<Runs>::open(metadata_dir);
        for problem in [settings.current().err(), runs.current().err()]
            .into_iter()
            .flatten()
        {
            tracing::warn!("{problem}");
        }
        let current = settings.current().cloned().unwrap_or_default();
        let rules = Scheduler::new(current.rules());
        Self(Arc::new(Inner {
            core: Mutex::new(Core {
                rules,
                waiters: HashMap::new(),
                loading: None,
                processes: HashMap::new(),
                left_unknown: HashMap::new(),
                may_load: current.may_load(),
                closed: false,
            }),
            settings: Mutex::new(settings),
            runs: Mutex::new(runs),
            changed: Notify::new(),
            began: Instant::now(),
        }))
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        lock(&self.0.core)
    }

    fn runs(&self) -> MutexGuard<'_, SavedFile<Runs>> {
        lock(&self.0.runs)
    }

    fn now(&self) -> Millis {
        self.0.began.elapsed().as_millis() as Millis
    }

    /// The owner's settings, while scheduling is on.
    fn settings_in_use(&self) -> Option<Settings> {
        let settings = lock(&self.0.settings);
        settings
            .current()
            .ok()
            .filter(|settings| settings.enabled)
            .cloned()
    }

    /// The request runs on this served model. Counted whether or not scheduling
    /// is on, so that it is right when it is turned on.
    pub(crate) fn runs_on(&self, slot: &Slot, caller: &Caller, model: &ServedModelStatus) {
        let key = key_of(model);
        if slot.counts_for(&key) {
            return;
        }
        let id = self.core().rules.run(key.clone(), who(caller));
        slot.set_turn(slot::Turn::new(self.clone(), id, key));
    }

    /// The request of a dropped [`slot::Turn`] ended.
    fn left(&self, id: RequestId) {
        let mut core = self.core();
        core.waiters.remove(&id);
        core.rules.leave(id);
        drop(core);
        self.0.changed.notify_one();
    }

    /// A request asks for a model that is not served. Wait until it is, if the
    /// scheduler can load it for this caller.
    pub(crate) async fn wait(
        &self,
        state: &AppState,
        asked: Asked<'_>,
    ) -> pumas_library::Result<Waited> {
        let Some(settings) = self.settings_in_use() else {
            return Ok(Waited::NotScheduled);
        };
        // Without a record its end would not be seen. A connector's call has
        // one, but no wishes: it is never scheduled.
        let (Some(record), Some(who)) = (asked.caller.open_record(), who(asked.caller)) else {
            return Ok(Waited::NotScheduled);
        };
        let slot = record.slot();
        let Some(hints) = slot.hints() else {
            return Ok(Waited::NotScheduled);
        };
        if let Some(refusal) = slot.refusal() {
            return Ok(Waited::Refused(refusal));
        }
        if slot.has_waited() {
            return Ok(Waited::NotScheduled);
        }
        let refuse = |waited, refusal: ScheduleRefusal| {
            slot.refused(waited, refusal.clone());
            Ok(Waited::Refused(refusal))
        };
        if let Some(reason) = hints.unusable {
            return refuse(
                None,
                ScheduleRefusal::new(ErrorCode::InvalidRequest, reason),
            );
        }
        if !hints.may_load {
            return Ok(Waited::NotScheduled);
        }
        let arrived = self.now();
        let mut in_memory = None;
        let mut planned = plan::plan(self, state, &settings, asked).await?;
        if let Planned::Load(load) = &planned {
            let key = &load.plan.key;
            if load.unknown || self.core().rules.is_unsettled(key) {
                // The router may be able to tell by now.
                if let Ok(RouterWord::Model(now)) = ask_router(state, &load.start, true).await {
                    self.core().rules.settled(key);
                    // It has its memory already, or is taking it.
                    in_memory = (now != LlamaModelState::Unloaded).then(|| key.clone());
                    let again = plan::plan(self, state, &settings, asked).await?;
                    planned = match (planned, again) {
                        // It is loaded where it is in memory, and nowhere else.
                        (Planned::Load(first), Planned::Load(again))
                            if in_memory.is_some() && first.plan.key != again.plan.key =>
                        {
                            Planned::Load(Box::new(Load {
                                joins: false,
                                unknown: false,
                                ..*first
                            }))
                        }
                        (_, again) => again,
                    };
                }
            }
        }
        let Load {
            mut plan,
            start,
            joins,
            profile_is_free,
            ..
        } = match planned {
            planned @ (Planned::NotOurs | Planned::Served) => {
                return Ok(match in_memory {
                    None if matches!(planned, Planned::Served) => Waited::Admitted,
                    None => Waited::NotScheduled,
                    // What the router told shows already.
                    Some(serving) => {
                        slot.admitted(self.now().saturating_sub(arrived), false, serving);
                        Waited::Admitted
                    }
                });
            }
            Planned::Refused(refusal) => return refuse(None, refusal),
            Planned::Load(load) => *load,
        };
        record.set_meant_model(ModelRef::Local(plan.key.model.clone()));
        if in_memory.is_some() {
            plan.needs = Needs::default();
        }
        // Shared calls pause while the owner waits (ADR 0017 section 3).
        let _owner = asked
            .caller
            .is_owner()
            .then(|| state.owner_activity.enter());
        let policy = state.api.access_policy().ok();
        let key = plan.key.clone();
        let request = Request {
            caller: pumas_scheduler::Caller {
                who: who.clone(),
                app: hints.app.as_ref().map(|app| app.as_str().to_owned()),
            },
            plan,
            max_wait: hints.max_wait,
            arrived,
            from_network: hints.from_network,
            joins,
            any_profile: asked.profile.is_none(),
        };
        let (answer, answered) = oneshot::channel();
        let entered = {
            let mut core = self.core();
            if core.closed {
                Err(quitting())
            } else if core.may_load.is_none() {
                // The owner turned it off since the request was planned.
                return Ok(Waited::NotScheduled);
            } else {
                match core.rules.arrive(self.now(), request) {
                    Ok(id) => {
                        let waiter = Waiter {
                            who,
                            operation: asked.operation.to_vec(),
                            group: hints.group.as_ref().map(|group| group.as_str().to_owned()),
                            loaded: core.loading.as_ref() == Some(&key),
                            key: key.clone(),
                            start,
                            profile_is_free,
                            endpoint: asked.endpoint,
                            answer,
                        };
                        core.waiters.insert(id, waiter);
                        Ok(id)
                    }
                    Err(refusal) => Err(refusal_for(asked.caller, policy.as_ref(), refusal)),
                }
            }
        };
        match entered {
            // From here on, dropping it is leaving.
            Ok(id) => slot.set_turn(slot::Turn::new(self.clone(), id, key)),
            Err(refusal) => return refuse(None, refusal),
        }
        self.0.changed.notify_one();

        let gone = async {
            match hints.disconnect {
                Some(disconnect) => disconnect.disconnected().await,
                None => std::future::pending().await,
            }
        };
        let answer = tokio::select! {
            // What the driver decided stands, also when the caller leaves now.
            biased;
            answer = answered => answer.unwrap_or(Answer::Cancelled(QUITTING)),
            () = state.shutdown_request.clone().requested() => Answer::Cancelled(QUITTING),
            () = gone => Answer::Cancelled("the caller left while the request waited"),
        };
        let waited = self.now().saturating_sub(arrived);
        match answer {
            Answer::Admitted { loaded, serving } => {
                slot.admitted(waited, loaded, serving);
                Ok(Waited::Admitted)
            }
            Answer::Refused(refusal) => refuse(
                Some(waited),
                refusal_for(asked.caller, policy.as_ref(), refusal),
            ),
            Answer::Denied(reason) => refuse(
                Some(waited),
                ScheduleRefusal::new(ErrorCode::AccessDenied, reason),
            ),
            Answer::Cancelled(reason) => {
                record.stopped();
                refuse(
                    Some(waited),
                    ScheduleRefusal::new(ErrorCode::Cancelled, reason),
                )
            }
        }
    }

    /// End the wait of a request. Whether `caller` had one of this number.
    pub(crate) fn cancel(&self, id: RequestId, caller: &Caller) -> bool {
        let mut core = self.core();
        let its_own = core
            .waiters
            .get(&id)
            .is_some_and(|waiter| caller.is_owner() || who(caller).as_ref() == Some(&waiter.who));
        let Some(waiter) = its_own.then(|| core.waiters.remove(&id)).flatten() else {
            return false;
        };
        core.rules.leave(id);
        drop(core);
        let _ = waiter
            .answer
            .send(Answer::Cancelled(match caller.is_owner() {
                true => "the owner of this Pumas cancelled the request while it waited",
                false => "the request was cancelled while it waited",
            }));
        self.0.changed.notify_one();
        true
    }

    fn cancel_all(&self, reason: &'static str, close: bool) {
        let mut core = self.core();
        core.closed |= close;
        for (id, waiter) in std::mem::take(&mut core.waiters) {
            core.rules.leave(id);
            let _ = waiter.answer.send(Answer::Cancelled(reason));
        }
    }

    /// The queue as `caller` may see it: the owner all of it, a key its own
    /// requests and the models it was granted.
    pub(crate) fn queue(&self, caller: &Caller, policy: Option<&AccessPolicy>) -> SchedulerQueue {
        let core = self.core();
        let status = core.rules.status(self.now());
        let sees = |key: &ServingKey| sees(caller, policy, &key.model);
        SchedulerQueue {
            waiting: status
                .waiting
                .into_iter()
                .filter(|waiting| {
                    caller.is_owner() || who(caller).as_ref() == Some(&waiting.caller.who)
                })
                .map(|waiting| WaitingRequest {
                    id: waiting.id.0,
                    caller: principal(&waiting.caller.who),
                    app: waiting.caller.app,
                    group: core
                        .waiters
                        .get(&waiting.id)
                        .and_then(|waiter| waiter.group.clone()),
                    model_id: waiting.key.model,
                    profile_id: waiting.key.profile,
                    waited_ms: waiting.waited,
                    left_ms: waiting.left,
                    reason: match waiting.waiting_for {
                        WaitingFor::ItsModel => "its model is being loaded".to_owned(),
                        WaitingFor::AnotherLoad(key) if sees(&key) => {
                            format!("{} is being loaded first", key.model)
                        }
                        WaitingFor::AnotherLoad(_) => "another model is being loaded first".into(),
                        WaitingFor::ItsTurn => "it is next".to_owned(),
                    },
                })
                .collect(),
            loading: status
                .loading
                .filter(|loading| sees(&loading.key))
                .map(|loading| LoadingModel {
                    model_id: loading.key.model,
                    profile_id: loading.key.profile,
                    elapsed_ms: loading.ran,
                    usual_ms: loading.usual_time,
                    can_be_stopped: false,
                }),
            running: {
                let mut running: BTreeMap<ServingKey, u32> = BTreeMap::new();
                for (key, whose) in status.running {
                    if caller.is_owner() || (whose.is_some() && who(caller) == whose) {
                        *running.entry(key).or_default() += 1;
                    }
                }
                let running = running.into_iter();
                running
                    .map(|(key, requests)| RunningModel {
                        model_id: key.model,
                        profile_id: key.profile,
                        requests,
                    })
                    .collect()
            },
        }
    }

    /// Everything the owner's window shows.
    pub(crate) fn state(&self, usage: Result<(), String>) -> RequestSchedulerState {
        let (settings, unreadable) = {
            let saved = lock(&self.0.settings);
            match saved.current() {
                Ok(settings) => (settings.clone(), None),
                Err(problem) => (Settings::default(), Some(problem)),
            }
        };
        let (model_runs, runs_problem) = match self.runs().current() {
            Ok(runs) => (runs.all().iter().map(run_shown).collect(), None),
            Err(problem) => (Vec::new(), Some(problem)),
        };
        RequestSchedulerState {
            enabled: settings.enabled,
            problem: unreadable.or(usage.err()).or(runs_problem),
            settings: settings.chosen(),
            most_places: settings::MOST_PLACES,
            keys_that_load: settings.keys_that_load.into_iter().collect(),
            queue: self.queue(&Caller::owner(), None),
            model_runs,
        }
    }

    /// A key that is gone holds nothing back for itself.
    pub(crate) fn forget_key(&self, key: &str) {
        let knows = |settings: &Settings| settings.keys_that_load.contains(key);
        if !lock(&self.0.settings).current().is_ok_and(knows) {
            return;
        }
        if let Err(reason) = self.set_key_may_load(key.to_owned(), false) {
            tracing::warn!("A revoked key is still among those that may load: {reason}");
        }
    }

    /// Whether scheduling is on.
    pub(crate) fn is_on(&self) -> bool {
        self.settings_in_use().is_some()
    }

    /// Change the settings: save them, then use them.
    fn change(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        let changed = {
            let mut saved = lock(&self.0.settings);
            let mut settings = saved.current()?.clone();
            change(&mut settings)?;
            saved.save(settings.clone())?;
            // Under the lock, so that the last one saved is the one in use.
            let mut core = self.core();
            core.rules.set_settings(settings.rules());
            core.may_load = settings.may_load();
            drop(core);
            settings
        };
        if !changed.enabled {
            self.cancel_all(
                "the owner of this Pumas turned request scheduling off",
                false,
            );
        }
        self.0.changed.notify_one();
        Ok(())
    }

    pub(crate) fn set(
        &self,
        enabled: Option<bool>,
        chosen: Option<RequestSchedulerSettings>,
    ) -> Result<(), String> {
        self.change(|settings| {
            if let Some(chosen) = chosen {
                settings.choose(chosen)?;
            }
            settings.enabled = enabled.unwrap_or(settings.enabled);
            Ok(())
        })
    }

    pub(crate) fn set_key_may_load(&self, key: String, may_load: bool) -> Result<(), String> {
        self.change(|settings| {
            match may_load {
                true => settings.keys_that_load.insert(key),
                false => settings.keys_that_load.remove(&key),
            };
            Ok(())
        })
    }

    /// A model was started with these settings, by whomever.
    pub(crate) async fn record_run(
        &self,
        request: ServeModelRequest,
        load_time: std::time::Duration,
    ) {
        let key = ServingKey::new(&request.model_id, request.config.profile_id.as_str());
        self.core().rules.settled(&key);
        let this = self.clone();
        let saved = tokio::task::spawn_blocking(move || {
            let mut saved = this.runs();
            let mut runs = saved.current()?.clone();
            runs.record(request, load_time.as_millis() as Millis);
            saved.save(runs)
        })
        .await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => tracing::warn!("The settings of a start were not kept: {reason}"),
            Err(error) => tracing::warn!(%error, "The settings of a start were not kept"),
        }
    }

    pub(crate) fn forget_run(&self, model_id: &str, profile_id: &str) -> Result<(), String> {
        let mut saved = self.runs();
        let mut runs = saved.current()?.clone();
        if !runs.forget(model_id, profile_id) {
            return Err(format!("no start of {model_id} on {profile_id} is kept"));
        }
        saved.save(runs)
    }
}

const QUITTING: &str = "Pumas is quitting";

fn quitting() -> ScheduleRefusal {
    ScheduleRefusal::new(ErrorCode::Cancelled, QUITTING)
}

fn run_shown(run: &settings::Run) -> ModelRun {
    let config = &run.config;
    ModelRun {
        model_id: run.model_id.clone(),
        profile_id: config.profile_id.as_str().to_owned(),
        provider: config.provider,
        model_alias: config.model_alias.clone(),
        device_mode: config.device_mode,
        context_size: config.context_size,
        started_at: run.started_at.clone(),
        load_ms: run.load_ms,
    }
}
