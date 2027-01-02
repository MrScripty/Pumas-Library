//! The request scheduler (ADR 0021): a request for a local model that is not
//! loaded waits while Pumas loads it.
//!
//! The rules are in `pumas-scheduler`. This is the place where a request waits
//! ([`RequestScheduler::wait`]) and the one driver ([`drive`]) that observes
//! what is served, asks the rules, and loads through the serving manager. It is
//! off until the owner turns it on; then every request is matched as before,
//! and only one that would be refused because its model is not loaded comes
//! here.

mod cloud;
mod driver;
mod owner_unload;
mod plan;
mod reads;
mod routes;
mod settings;
mod slot;
#[cfg(test)]
mod tests;

pub(crate) use driver::{drive, view};
pub(crate) use owner_unload::{OwnerUnload, OwnerUnloads};
use plan::may_load;
pub(crate) use plan::{unloaded_models, Asked, UnloadedModel};
pub(crate) use routes::{
    handle_cancel, handle_lease, handle_preview, handle_release, handle_status,
};
pub(crate) use slot::{
    FromNetwork, Hints, Slot, LOADED_HEADER, LOAD_HEADER, MAX_WAIT_HEADER, PRIORITY_HEADER,
    WAITED_HEADER,
};

use crate::access::Caller;
use crate::contract::model_operations::ErrorCode;
use crate::contract::{
    LoadedModel, LoadingModel, ModelChange, ModelChangeKind, ModelLease, ModelRun, Protection,
    ProviderQueue, RequestSchedulerSettings, RequestSchedulerState, SchedulerQueue, UnloadingModel,
    WaitingRequest,
};
use crate::handlers::{ask_router, RouterWord};
use crate::provider_clients::LlamaModelState;
use crate::request_record::RequestRecord;
use crate::saved_file::SavedFile;
use crate::server::AppState;
use plan::{Load, Planned};
use pumas_library::access::{AccessPolicy, ModelRef, OperationName, Principal};
use pumas_library::models::{
    ModelServeErrorCode, RuntimeProfileId, ServeModelRequest, ServedModelLoadState,
    ServedModelStatus,
};
use pumas_library::OpenAiGatewayEndpoint;
use pumas_scheduler::{
    LeaseId, LoadOutcome, Millis, Needs, Priority, Refusal, RefusalCode, Request, RequestId,
    Scheduler, ServingKey, UnloadOutcome, UnloadReason, WaitingFor, Who,
};
use reads::Reads;
use settings::{Runs, Settings};
use std::collections::{BTreeSet, HashMap, VecDeque};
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
        /// The one it had in the end, which the owner can have lowered.
        priority: Priority,
    },
    Refused(Refusal),
    /// It lost the permission it had when it began to wait.
    Denied(String),
    Cancelled(&'static str),
}

/// What a drive that hangs looks like from here.
const NO_ANSWER: &str = "a drive or the graphics driver may hang";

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
    priority: Priority,
    answer: oneshot::Sender<Answer>,
}

pub(crate) struct Core {
    rules: Scheduler,
    waiters: HashMap<RequestId, Waiter>,
    cloud_waiters: HashMap<RequestId, cloud::CloudWaiter>,
    /// The names of the cloud providers that requests went to, by id.
    provider_names: HashMap<String, String>,
    /// The model the driver loads now.
    loading: Option<ServingKey>,
    /// The process of each runtime profile when it was last looked at.
    processes: HashMap<String, u32>,
    /// The process that a load with an unknown outcome was left in.
    left_unknown: HashMap<String, u32>,
    /// The keys that may have models loaded, while scheduling is on.
    may_load: Option<BTreeSet<String>>,
    /// The model the driver unloads now, and why.
    unloading: Option<(ServingKey, UnloadReason)>,
    /// How many of its loads and unloads ended.
    ended: u64,
    /// How often what is loaded changed, or a load or unload ended. An answer
    /// about a model from before that is of no use.
    round: u64,
    /// What was loaded at the last look.
    loaded: BTreeSet<ServingKey>,
    /// What the loaded models hold that somebody else started, for as long as
    /// they are served.
    holds: HashMap<ServingKey, driver::Holds>,
    /// What it loaded and unloaded last, latest first.
    changes: VecDeque<Change>,
    /// How the requests that run or wait are ended.
    ends: HashMap<RequestId, crate::http_transport::RequestDisconnect>,
    /// Pumas is quitting: nobody waits any more.
    closed: bool,
}

/// A load or unload that ended.
struct Change {
    at: String,
    kind: ModelChangeKind,
    key: ServingKey,
    why: Reason,
}

enum Reason {
    Asked,
    Unload(UnloadReason),
    /// The runtime's words.
    Failed(String),
}

/// As many changes as are shown.
const CHANGES: usize = 20;

impl Core {
    fn note(&mut self, kind: ModelChangeKind, key: ServingKey, why: Reason) {
        self.changes.truncate(CHANGES - 1);
        self.changes.push_front(Change {
            at: chrono::Utc::now().to_rfc3339(),
            kind,
            key,
            why,
        });
    }

    /// The requests of this caller go no further ahead than this any more.
    fn lower_priority(&mut self, who: &Who, at_most: Priority) {
        self.rules.lower_priority(who, at_most);
        for waiter in self.waiters.values_mut().filter(|it| it.who == *who) {
            waiter.priority = waiter.priority.min(at_most);
        }
        for waiter in self.cloud_waiters.values_mut().filter(|it| it.who == *who) {
            waiter.priority = waiter.priority.min(at_most);
        }
    }

    fn load_ended(&mut self, outcome: &LoadOutcome) {
        self.ended += 1;
        self.round += 1;
        let Some(key) = self.loading.take() else {
            return;
        };
        match outcome {
            LoadOutcome::Loaded => self.note(ModelChangeKind::Loaded, key, Reason::Asked),
            LoadOutcome::Failed(reason) | LoadOutcome::Unknown(reason) => {
                let why = Reason::Failed(reason.clone());
                self.note(ModelChangeKind::LoadFailed, key, why);
            }
        }
    }

    fn unload_ended(&mut self, outcome: &UnloadOutcome) {
        self.ended += 1;
        // One that was not begun changed nothing, so what was answered since counts.
        self.round += match outcome {
            UnloadOutcome::InUse | UnloadOutcome::Withdrawn | UnloadOutcome::InVain(_) => 0,
            UnloadOutcome::Unloaded | UnloadOutcome::NotThere | UnloadOutcome::Failed(_) => 1,
        };
        let Some((key, reason)) = self.unloading.take() else {
            return;
        };
        match outcome {
            UnloadOutcome::Unloaded => {
                self.note(ModelChangeKind::Unloaded, key, Reason::Unload(reason));
            }
            // It is tried again when the runtime is idle, or was not begun.
            UnloadOutcome::InUse
            | UnloadOutcome::NotThere
            | UnloadOutcome::Withdrawn
            | UnloadOutcome::InVain(_) => {}
            UnloadOutcome::Failed(reason) => {
                let why = Reason::Failed(reason.clone());
                self.note(ModelChangeKind::UnloadFailed, key, why);
            }
        }
    }
}

struct Inner {
    core: Mutex<Core>,
    reads: Reads,
    /// What a loaded model holds was found out.
    measured: Notify,
    settings: Mutex<SavedFile<Settings>>,
    runs: Mutex<SavedFile<Runs>>,
    /// The driver has something to do.
    changed: Notify,
    /// An unload ended, or none will any more.
    unload_ended: Notify,
    /// A request ended.
    left: Notify,
    /// The unloads the owner asked for, which go on now.
    owner_unloads: Mutex<HashMap<ServingKey, owner_unload::Running>>,
    began: Instant,
    /// The free memory of a test, instead of this computer's.
    #[cfg(test)]
    memory: Mutex<Option<tests::FreeMemory>>,
    #[cfg(test)]
    views: tests::Gate,
    /// Holds an unload before anything of it is done.
    #[cfg(test)]
    unloads: tests::Gate,
    /// Holds a start whose model is loaded, before it ends.
    #[cfg(test)]
    saves: tests::Gate,
    #[cfg(test)]
    state: Mutex<std::sync::Weak<AppState>>,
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

fn app_of(hints: &Hints) -> Option<String> {
    hints.app.as_ref().map(|app| app.as_str().to_owned())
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
        RefusalCode::RateLimited => ErrorCode::RateLimited,
        RefusalCode::NotLoadable | RefusalCode::NotLoaded => ErrorCode::CapabilityUnavailable,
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

/// Why a loaded model takes no new request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeepsOut {
    /// It is being unloaded, which its runtime may refuse.
    Goes,
    /// It makes way for another model once it is idle.
    MakesWay,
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
                cloud_waiters: HashMap::new(),
                provider_names: HashMap::new(),
                loading: None,
                processes: HashMap::new(),
                left_unknown: HashMap::new(),
                may_load: current.may_load(),
                unloading: None,
                ended: 0,
                round: 0,
                loaded: BTreeSet::new(),
                holds: HashMap::new(),
                changes: VecDeque::new(),
                ends: HashMap::new(),
                closed: false,
            }),
            reads: Reads::default(),
            measured: Notify::new(),
            settings: Mutex::new(settings),
            runs: Mutex::new(runs),
            changed: Notify::new(),
            unload_ended: Notify::new(),
            left: Notify::new(),
            owner_unloads: Mutex::default(),
            began: Instant::now(),
            #[cfg(test)]
            memory: Mutex::default(),
            #[cfg(test)]
            views: tests::Gate::default(),
            #[cfg(test)]
            unloads: tests::Gate::default(),
            #[cfg(test)]
            saves: tests::Gate::default(),
            #[cfg(test)]
            state: Mutex::default(),
        }))
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        lock(&self.0.core)
    }

    fn reads(&self) -> &Reads {
        &self.0.reads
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

    /// Whether the request was let onto this model already. An unload by the owner
    /// waits for it then, also before it is sent.
    pub(crate) fn has_let_on(&self, slot: &Slot, model: &ServedModelStatus) -> bool {
        slot.counts_for(&key_of(model))
    }

    /// The request runs on this served model. Counted whether or not scheduling
    /// is on, so that it is right when it is turned on. False when nothing new may
    /// run on the model: it is being unloaded, or makes way for another one.
    pub(crate) fn runs_on(&self, slot: &Slot, caller: &Caller, model: &ServedModelStatus) -> bool {
        let key = key_of(model);
        if slot.counts_for(&key) {
            return true;
        }
        let its = who(caller).map(|who| pumas_scheduler::Caller {
            who,
            app: slot.hints().and_then(|hints| app_of(&hints)),
        });
        let priority = self.priority_of(slot, caller);
        let now = self.now();
        let id = {
            let mut core = self.core();
            let Some(id) = core.rules.run(now, &key, its.as_ref(), priority) else {
                return false;
            };
            core.ends.extend(slot.end().map(|end| (id, end)));
            id
        };
        if self.settings_in_use().is_some() {
            slot.has_priority(priority);
        }
        slot.set_turn(slot::Turn::new(self.clone(), id, key));
        true
    }

    /// Whether a request of this priority has to wait although the model is
    /// loaded: it is being unloaded, or makes way for another one.
    fn holds_back(&self, key: &ServingKey, priority: Priority) -> bool {
        self.keeps_out(key, priority).is_some()
    }

    fn keeps_out(&self, key: &ServingKey, priority: Priority) -> Option<KeepsOut> {
        let now = self.now();
        let core = self.core();
        match core.rules.is_going(key) {
            true => Some(KeepsOut::Goes),
            false => core
                .rules
                .makes_way(now, key, priority)
                .then_some(KeepsOut::MakesWay),
        }
    }

    /// Whether the scheduler unloads this model now.
    fn unloads(&self, key: &ServingKey) -> bool {
        self.core().rules.is_going(key)
    }

    /// What the request asks for, as far as its caller may have it.
    fn priority_of(&self, slot: &Slot, caller: &Caller) -> Priority {
        let asked = slot.hints().and_then(|hints| hints.priority);
        let asked = asked.unwrap_or_default();
        let may_be_interactive = match caller.principal() {
            Principal::Owner => true,
            Principal::EndpointKey(id) => lock(&self.0.settings)
                .current()
                .is_ok_and(|settings| settings.interactive_keys.contains(id)),
            _ => false,
        };
        match may_be_interactive {
            true => asked,
            false => asked.min(Priority::Normal),
        }
    }

    /// Have a request that waits with this priority wait with what its caller
    /// may have now.
    fn lower_if_not_allowed(&self, slot: &Slot, caller: &Caller, priority: Priority) {
        if let Some(who) = who(caller).filter(|_| self.priority_of(slot, caller) < priority) {
            self.core().lower_priority(&who, Priority::Normal);
        }
    }

    /// What is served changed, and nobody else tells of it.
    pub(crate) fn look_again(&self) {
        self.0.changed.notify_one();
    }

    /// The request of a dropped [`slot::Turn`] ended.
    fn left(&self, id: RequestId) {
        let now = self.now();
        let mut core = self.core();
        core.waiters.remove(&id);
        core.cloud_waiters.remove(&id);
        core.ends.remove(&id);
        core.rules.leave(now, id);
        core.cloud_goes_on(now);
        drop(core);
        self.0.changed.notify_one();
        self.0.left.notify_waiters();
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
        let priority = self.priority_of(slot, asked.caller);
        slot.has_priority(priority);
        let arrived = self.now();
        let mut in_memory = false;
        let mut failed_before = false;
        let mut planned = self.plan(state, &settings, asked, &record).await?;
        if let Planned::Load(load) = &planned {
            let key = load.plan.key.clone();
            if load.unknown || self.core().rules.is_unsettled(&key) {
                // The router may be able to tell by now.
                match ask_router(state, &load.start, false).await {
                    Ok(RouterWord::Model(LlamaModelState::Unloaded) | RouterWord::Gone) => {
                        self.core().rules.settled(&key);
                        planned = self.plan(state, &settings, asked, &record).await?;
                    }
                    // It has its memory already, or is taking it. So it is loaded
                    // there and nowhere else, unless that is done by now.
                    Ok(RouterWord::Model(_)) => {
                        in_memory = true;
                        failed_before = !load.unknown;
                        let again = self.plan(state, &settings, asked, &record).await?;
                        if matches!(again, Planned::Served) {
                            planned = again;
                        }
                    }
                    _ => {}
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
            Planned::NotOurs => return Ok(Waited::NotScheduled),
            // Looked up again, it is found.
            Planned::Served => return Ok(Waited::Admitted),
            Planned::Refused(refusal) => return refuse(None, refusal),
            Planned::Load(load) => *load,
        };
        record.set_meant_model(ModelRef::Local(plan.key.model.clone()));
        if in_memory {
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
                app: app_of(&hints),
            },
            plan,
            max_wait: hints.max_wait,
            arrived,
            from_network: hints.from_network,
            // It goes on with a load, instead of waiting for one that failed.
            joins: joins && !in_memory,
            takes_over: in_memory,
            failed_before,
            any_profile: asked.profile.is_none(),
            priority,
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
                            priority,
                            answer,
                        };
                        core.waiters.insert(id, waiter);
                        core.ends.extend(slot.end().map(|end| (id, end)));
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
        // The owner can have taken the leave to go first away while the request
        // was planned, when it did not wait yet.
        self.lower_if_not_allowed(slot, asked.caller, priority);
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
            Answer::Admitted {
                loaded,
                serving,
                priority,
            } => {
                slot.has_priority(priority);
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
        let now = self.now();
        let mut core = self.core();
        let its_own = |of: &Who| caller.is_owner() || who(caller).as_ref() == Some(of);
        let local = core.waiters.get(&id).is_some_and(|it| its_own(&it.who));
        let cloud = core.cloud_waiters.get(&id);
        let cloud = cloud.is_some_and(|it| its_own(&it.who));
        let answer = match (local, cloud) {
            (true, _) => core.waiters.remove(&id).map(|waiter| waiter.answer),
            (_, true) => core.cloud_waiters.remove(&id).map(|waiter| waiter.answer),
            _ => None,
        };
        let Some(answer) = answer else {
            return false;
        };
        core.rules.leave(now, id);
        drop(core);
        let _ = answer.send(Answer::Cancelled(match caller.is_owner() {
            true => "the owner of this Pumas cancelled the request while it waited",
            false => "the request was cancelled while it waited",
        }));
        self.0.changed.notify_one();
        true
    }

    fn cancel_all(&self, reason: &'static str, close: bool) {
        let now = self.now();
        let mut core = self.core();
        core.closed |= close;
        let local = std::mem::take(&mut core.waiters).into_iter();
        let cloud = std::mem::take(&mut core.cloud_waiters).into_iter();
        let answers = local
            .map(|(id, waiter)| (id, waiter.answer))
            .chain(cloud.map(|(id, waiter)| (id, waiter.answer)));
        for (id, answer) in answers {
            core.rules.leave(now, id);
            let _ = answer.send(Answer::Cancelled(reason));
        }
    }

    #[cfg(test)]
    pub(crate) fn owners_queue(&self) -> SchedulerQueue {
        let core = self.core();
        self.queue(&core, &core.rules, &Caller::owner(), None)
    }

    /// The queue as `caller` may see it: the owner all of it, a key its own
    /// requests and the models it was granted. `rules` are those of a [`view`].
    pub(crate) fn queue(
        &self,
        core: &Core,
        rules: &Scheduler,
        caller: &Caller,
        policy: Option<&AccessPolicy>,
    ) -> SchedulerQueue {
        let status = rules.status(self.now());
        let sees = |key: &ServingKey| sees(caller, policy, &key.model);
        let name = |key: &ServingKey| match sees(key) {
            true => key.model.clone(),
            false => "another model".to_owned(),
        };
        let provider_name = |id: String| core.provider_names.get(&id).cloned().unwrap_or(id);
        let unload_reason = |reason: &UnloadReason| match reason {
            UnloadReason::MakesRoomFor(key) => format!("it makes room for {}", name(key)),
            UnloadReason::Idle => "no request used it for a while".to_owned(),
        };
        let its_own = |of: &pumas_scheduler::Caller| {
            caller.is_owner() || who(caller).as_ref() == Some(&of.who)
        };
        SchedulerQueue {
            waiting: status
                .waiting
                .into_iter()
                .filter(|waiting| its_own(&waiting.caller))
                .map(|waiting| WaitingRequest {
                    id: waiting.id.0,
                    caller: principal(&waiting.caller.who),
                    app: waiting.caller.app,
                    group: core
                        .waiters
                        .get(&waiting.id)
                        .map(|waiter| &waiter.group)
                        .or_else(|| Some(&core.cloud_waiters.get(&waiting.id)?.group))
                        .cloned()
                        .flatten(),
                    model_id: waiting.key.model,
                    profile_id: waiting.key.profile,
                    waited_ms: waiting.waited,
                    left_ms: waiting.left,
                    priority: waiting.priority.into(),
                    reason: match waiting.waiting_for {
                        WaitingFor::ItsModel => "its model is being loaded".to_owned(),
                        WaitingFor::AnotherLoad(key) => {
                            format!("{} is being loaded first", name(&key))
                        }
                        WaitingFor::Unload(key) => format!("{} is being unloaded", name(&key)),
                        WaitingFor::InUse(keys) => {
                            let names: Vec<_> = keys.iter().map(name).collect();
                            format!("it needs the memory of {}, in use now", names.join(", "))
                        }
                        WaitingFor::ExpectsMore(keys) => {
                            let names: Vec<_> = keys.iter().map(name).collect();
                            format!(
                                "it needs the memory of {}, for which more requests are expected",
                                names.join(", ")
                            )
                        }
                        WaitingFor::MakesWay(key) => {
                            format!("its model makes way for {} first", name(&key))
                        }
                        WaitingFor::NoAnswer => {
                            format!("whether its model can be loaded gets no answer; {NO_ANSWER}")
                        }
                        WaitingFor::ProviderOpens {
                            provider,
                            of_model,
                            left,
                        } => format!(
                            "{} asked Pumas to wait for {} s more{}",
                            provider_name(provider),
                            left.div_ceil(1000),
                            if of_model { " with this model" } else { "" }
                        ),
                        WaitingFor::ProviderLimit { provider, limit } => {
                            // How much is asked of it is the owner's to know.
                            let run = match caller.is_owner().then_some(limit) {
                                Some(1) => "1 request runs".to_owned(),
                                Some(limit) => format!("{limit} requests run"),
                                None => "requests run".to_owned(),
                            };
                            format!("{run} at {}, as many as may", provider_name(provider))
                        }
                        WaitingFor::Money => {
                            "running requests hold what is left of a budget".to_owned()
                        }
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
            unloading: status
                .unloading
                .filter(|(unloading, _)| sees(&unloading.key))
                .map(|(unloading, reason)| UnloadingModel {
                    model_id: unloading.key.model,
                    profile_id: unloading.key.profile,
                    elapsed_ms: unloading.ran,
                    reason: unload_reason(&reason),
                }),
            loaded: status
                .loaded
                .into_iter()
                .filter(|loaded| sees(&loaded.key))
                .map(|loaded| LoadedModel {
                    model_id: loaded.key.model,
                    profile_id: loaded.key.profile,
                    by_scheduler: loaded.ours,
                    requests: loaded
                        .requests
                        .iter()
                        .filter(|whose| {
                            caller.is_owner() || (whose.is_some() && **whose == who(caller))
                        })
                        .count() as u32,
                    idle_ms: loaded.idle,
                    kept: loaded.protection.map(protection),
                })
                .collect(),
            leases: status
                .leases
                .into_iter()
                .filter(|(_, lease)| its_own(&lease.caller))
                .map(|(id, lease)| self.lease_shown(id, lease))
                .collect(),
            // How much is asked of a provider is the owner's to know.
            providers: (status.providers.into_iter())
                .filter(|_| caller.is_owner())
                .map(|provider| ProviderQueue {
                    provider_id: provider.provider,
                    running: provider.running as u32,
                    limit: provider.limit.map(|limit| limit as u32),
                    closed_ms: provider.closed_for,
                })
                .collect(),
            changes: core
                .changes
                .iter()
                .filter(|change| sees(&change.key))
                .map(|change| ModelChange {
                    at: change.at.clone(),
                    change: change.kind,
                    model_id: change.key.model.clone(),
                    profile_id: change.key.profile.clone(),
                    reason: match &change.why {
                        Reason::Asked => "a request asked for it".to_owned(),
                        Reason::Unload(reason) => unload_reason(reason),
                        Reason::Failed(reason) => told(caller, reason),
                    },
                })
                .collect(),
        }
    }

    fn lease_shown(&self, id: LeaseId, lease: pumas_scheduler::Lease) -> ModelLease {
        ModelLease {
            id: id.0,
            caller: principal(&lease.caller.who),
            app: lease.caller.app,
            model_id: lease.key.model,
            profile_id: lease.key.profile,
            left_ms: lease.until.saturating_sub(self.now()),
        }
    }

    /// Keep the model loaded, if this [`view`] shows it so.
    fn lease(
        &self,
        core: &mut Core,
        rules: &Scheduler,
        caller: pumas_scheduler::Caller,
        key: ServingKey,
        seconds: Option<u32>,
    ) -> Result<ModelLease, Refusal> {
        let time = seconds.map(|seconds| u64::from(seconds) * 1000);
        let loaded = rules.is_loaded(&key) && rules.takes_requests(&key);
        let leased = (core.rules).lease(self.now(), caller, key, time, loaded);
        // One that is renewed can end sooner than before.
        self.0.changed.notify_one();
        leased.map(|(id, lease)| self.lease_shown(id, lease))
    }

    /// End a lease. Whether `caller` had one of this number.
    pub(crate) fn release(&self, id: LeaseId, caller: &Caller) -> bool {
        let its_own = |of: &pumas_scheduler::Caller| {
            caller.is_owner() || who(caller).as_ref() == Some(&of.who)
        };
        let released = self.core().rules.release(id, its_own);
        self.0.changed.notify_one();
        released
    }

    /// Everything the owner's window shows, with the queue as the owner sees it.
    pub(crate) fn state(
        &self,
        queue: SchedulerQueue,
        usage: Result<(), String>,
    ) -> RequestSchedulerState {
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
            interactive_keys: settings.interactive_keys.into_iter().collect(),
            pinned_models: settings.pinned_models.into_iter().collect(),
            queue,
            model_runs,
        }
    }

    /// A key that is gone holds nothing back for itself.
    pub(crate) fn forget_key(&self, key: &str) {
        let knows = |settings: &Settings| {
            settings.keys_that_load.contains(key) || settings.interactive_keys.contains(key)
        };
        if !lock(&self.0.settings).current().is_ok_and(knows) {
            return;
        }
        let forgotten = self.change(|settings| {
            settings.keys_that_load.remove(key);
            settings.interactive_keys.remove(key);
            Ok(())
        });
        if let Err(reason) = forgotten {
            tracing::warn!("A revoked key is still in the scheduler's settings: {reason}");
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
            let Core {
                rules, may_load, ..
            } = &mut *core;
            // Now, or it would have them back if it got the leave back at once.
            rules.end_leases(|lease| match &lease.caller.who {
                Who::Owner => true,
                Who::Key(key) => may_load.as_ref().is_some_and(|keys| keys.contains(key)),
            });
            // A limit may have gone.
            core.cloud_goes_on(self.now());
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

    pub(crate) fn set_key_may_be_interactive(&self, key: String, may: bool) -> Result<(), String> {
        let who = Who::Key(key.clone());
        self.change(|settings| {
            match may {
                true => settings.interactive_keys.insert(key),
                false => settings.interactive_keys.remove(&key),
            };
            Ok(())
        })?;
        if !may {
            // Also for those that wait already.
            self.core().lower_priority(&who, Priority::Normal);
            self.0.changed.notify_one();
        }
        Ok(())
    }

    pub(crate) fn set_model_pinned(&self, model: String, pinned: bool) -> Result<(), String> {
        self.change(|settings| {
            match pinned {
                true => settings.pinned_models.insert(model),
                false => settings.pinned_models.remove(&model),
            };
            Ok(())
        })
    }

    /// Somebody other than the scheduler asks to start the model. When the
    /// scheduler is unloading it this moment, that ends first, or it would undo
    /// the start. To be kept until the start is over.
    pub(crate) async fn started_by_owner(
        &self,
        model_id: &str,
        profile: &RuntimeProfileId,
    ) -> OwnerStart {
        let key = ServingKey::new(model_id.trim(), profile.as_str());
        self.core().rules.started_by_owner(key.clone());
        let start = OwnerStart {
            scheduler: self.clone(),
            key: key.clone(),
        };
        self.unload_ended(&key).await;
        start
    }

    /// Wait while the scheduler unloads this model. False when Pumas quits.
    async fn unload_ended(&self, key: &ServingKey) -> bool {
        loop {
            let mut ended = std::pin::pin!(self.0.unload_ended.notified());
            ended.as_mut().enable();
            if self.core().closed {
                return false;
            }
            if !self.unloads(key) {
                return true;
            }
            ended.await;
        }
    }

    /// What can be done for a request. While the model it means is being unloaded
    /// and cannot be loaded again, for whatever reason, that is only known when
    /// the unload ends: its runtime may refuse it.
    async fn plan(
        &self,
        state: &AppState,
        settings: &Settings,
        asked: Asked<'_>,
        record: &RequestRecord,
    ) -> pumas_library::Result<Planned> {
        loop {
            let plan::Plan { planned, going } = tokio::select! {
                biased;
                plan = plan::plan(self, state, settings, asked) => plan?,
                refusal = self.no_plan(state, record, asked.model) => {
                    return Ok(Planned::Refused(refusal))
                }
            };
            match (&planned, going) {
                (Planned::Refused(_) | Planned::NotOurs, Some(key))
                    if self.outlasts_unload(record, &key).await => {}
                _ => return Ok(planned),
            }
        }
    }

    /// Why it is over for a request before anybody knows how to load its model, as
    /// when its drive gives no answer.
    async fn no_plan(
        &self,
        state: &AppState,
        record: &RequestRecord,
        model: &str,
    ) -> ScheduleRefusal {
        let (until, gone) = self.stays(record.slot());
        // A plan takes a moment, also for one that wants no wait.
        let until = until.max(Instant::now() + driver::SILENT_AFTER);
        let reason = tokio::select! {
            () = tokio::time::sleep_until(until) => {
                let reason = format!("whether {model} can be loaded got no answer; {NO_ANSWER}");
                return ScheduleRefusal {
                    retry_after: Some(5_000),
                    ..ScheduleRefusal::new(ErrorCode::WaitExpired, reason)
                };
            }
            () = state.shutdown_request.clone().requested() => QUITTING,
            () = gone => "the caller left while the request waited",
        };
        record.stopped();
        ScheduleRefusal::new(ErrorCode::Cancelled, reason)
    }

    /// Until when a request may wait in all, and the end of its client.
    fn stays(&self, slot: &Slot) -> (Instant, impl std::future::Future<Output = ()>) {
        let (own, disconnect) = match slot.hints() {
            Some(hints) => (hints.max_wait, hints.disconnect),
            None => (None, None),
        };
        let longest = self.core().rules.settings().max_wait;
        let longest = own.map_or(longest, |own| own.min(longest));
        let until = slot.stays_until(self.now() + longest);
        let until = self.0.began + std::time::Duration::from_millis(until);
        let gone = async {
            match disconnect {
                Some(disconnect) => disconnect.disconnected().await,
                None => std::future::pending().await,
            }
        };
        (until, gone)
    }

    /// A request found this model while the scheduler unloads it. One that may
    /// have it loaded again goes on to [`RequestScheduler::wait`], and one that
    /// wants no wait is answered now. For any other, wait for the end of the
    /// unload. Whether to look for the model again.
    pub(crate) async fn may_have_stayed(&self, caller: &Caller, model: &ServedModelStatus) -> bool {
        let Some(record) = caller.open_record() else {
            return false;
        };
        let slot = record.slot();
        let key = key_of(model);
        // For how long it makes way for others is not known.
        if !self.unloads(&key) && self.holds_back(&key, self.priority_of(slot, caller)) {
            return false;
        }
        let hints = slot.hints();
        if let Some(hints) = &hints {
            let settings = self.settings_in_use();
            if !hints.may_load || settings.is_some_and(|settings| may_load(&settings, caller)) {
                return false;
            }
        }
        self.outlasts_unload(&record, &key).await
    }

    /// Wait for the end of an unload as long as the request may, without a place
    /// in the queue. False when its time is over, its client left or Pumas quits
    /// before that.
    async fn outlasts_unload(&self, record: &RequestRecord, key: &ServingKey) -> bool {
        let (until, gone) = self.stays(record.slot());
        tokio::select! {
            ended = self.unload_ended(key) => ended,
            () = tokio::time::sleep_until(until) => false,
            () = gone => {
                record.stopped();
                false
            }
        }
    }

    /// A model was started with these settings, by whomever.
    pub(crate) async fn record_run(
        &self,
        request: ServeModelRequest,
        load_time: std::time::Duration,
    ) {
        let key = ServingKey::new(&request.model_id, request.config.profile_id.as_str());
        self.core().rules.settled(&key);
        #[cfg(test)]
        self.0.saves.pass().await;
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

/// The owner starts a model, until this is dropped.
#[must_use]
pub(crate) struct OwnerStart {
    scheduler: RequestScheduler,
    key: ServingKey,
}

impl Drop for OwnerStart {
    fn drop(&mut self) {
        let now = self.scheduler.now();
        (self.scheduler.core().rules).owner_start_ended(now, &self.key);
        self.scheduler.look_again();
    }
}

fn protection(because: pumas_scheduler::Protection) -> Protection {
    match because {
        pumas_scheduler::Protection::Pinned => Protection::Pinned,
        pumas_scheduler::Protection::StartedByOwner => Protection::StartedByOwner,
        pumas_scheduler::Protection::InUse => Protection::InUse,
        pumas_scheduler::Protection::Leased => Protection::Leased,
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
