//! Session custody for managed binary profiles. PID files are diagnostics, never
//! authority to adopt or signal a process. Unix leaders remain unreaped until
//! group cleanup completes; Windows generations retain a kill-on-close Job.
//!
//! Each launch records its PID with an identity sidecar (see
//! `platform::process_identity`). A PID file left by a crashed session is
//! reclaimed only when its record proves the recorded process is gone; a live
//! or unprovable record still blocks the launch, with a reason. A child does
//! not outlive a crashed Pumas: on Linux its leader is bound to its
//! supervising worker thread with `PR_SET_PDEATHSIG`, on Windows its Job is
//! kill-on-close, and on macOS a watcher in its process group ends the group
//! (see `ManagedChild::spawn_bound_to_thread`).

use super::engine_exit::{EngineExit, OwnedRuntimeFate, OwnedRuntimeLaunch};
use super::router_model_operation::{
    OwnedRouterModelOperation, RouterModelState, UnsettledRouterLoad,
};
use super::{
    RuntimeProfileLaunchSpec, RuntimeProfileOperationGuard, RuntimeProfileStatusPublisher,
};
use crate::models::{
    LaunchResponse, RuntimeEndpointUrl, RuntimeLifecycleState, RuntimeProfileId,
    RuntimeProfileStatus,
};
use crate::platform::managed_child::{ManagedChild, ManagedListenerCustody};
use crate::process::BinaryLaunchConfig;
use crate::{PumasError, Result};
use futures::future::{BoxFuture, FutureExt, Shared};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;

const OBSERVATION_INTERVAL: Duration = Duration::from_millis(20);
const STOP_WAIT: Duration = Duration::from_secs(7);
type ChildDrainResult = std::result::Result<(), Arc<String>>;
#[derive(Clone)]
struct ChildDrainCompletion(Shared<BoxFuture<'static, ChildDrainResult>>);
impl std::fmt::Debug for ChildDrainCompletion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ChildDrainCompletion")
    }
}

/// In-memory identity of a process launched by this API instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedRuntimeProfileObservation {
    pub generation: u64,
    pub pid: Option<u32>,
    pub state: RuntimeLifecycleState,
    pub endpoint_url: RuntimeEndpointUrl,
    pub model_path: Option<PathBuf>,
    /// Explicit launch override; absence leaves runtime default selection intact.
    pub context_size: Option<u32>,
}

/// Receipt bound to the exact session admitted by a launch call.
#[derive(Debug, Clone)]
pub struct OwnedRuntimeProfileLaunchReceipt {
    pub response: LaunchResponse,
    pub observation: Option<OwnedRuntimeProfileObservation>,
    /// The output parsers a Tier 1 server launch chose for its model.
    pub output_parsers: Option<crate::models::ServedOutputParsers>,
}

#[derive(Debug, Default)]
pub(crate) struct RuntimeProfileProcessOwner {
    store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    registry: Mutex<Registry>,
    /// Where sessions push their own status transitions. Without one (unit
    /// fixtures) the status is still read on demand through `statuses`.
    status_publisher: Option<RuntimeProfileStatusPublisher>,
}

#[derive(Debug, Default)]
struct Registry {
    closed: bool,
    generation: u64,
    sessions: HashMap<RuntimeProfileId, Arc<Session>>,
    #[cfg(all(test, target_os = "linux"))]
    launch_reply_gate: Option<Arc<tokio::sync::Notify>>,
}

#[derive(Debug)]
struct Session {
    store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    spec: RuntimeProfileLaunchSpec,
    generation: u64,
    model_path: Option<PathBuf>,
    context_size: Option<u32>,
    router_models: Option<Arc<Mutex<RouterModelState>>>,
    stop: AtomicBool,
    /// The process ended by itself: seen before its descendants are drained,
    /// so a request it was working on learns why without waiting for that.
    exit: Arc<OnceLock<EngineExit>>,
    child_custody: Arc<crate::platform::managed_child::ManagedChildCustodySlot>,
    state: Mutex<SessionState>,
    observer_stop: tokio::sync::watch::Sender<bool>,
    observer_terminal: tokio::sync::watch::Sender<Option<bool>>,
    status_publisher: Option<RuntimeProfileStatusPublisher>,
}

impl Session {
    /// Push the session's current status, so a process that exits or fails by
    /// itself reaches update-stream subscribers without anyone reading status.
    /// Called after the state lock is released: the journal lock is taken
    /// before session locks when a snapshot overlays owned statuses.
    fn publish_status(&self) {
        let Some(publisher) = &self.status_publisher else {
            return;
        };
        let Ok(status) = self.state.lock().map(|state| state.status.clone()) else {
            tracing::warn!(
                profile_id = self.spec.profile_id.as_str(),
                "Runtime status not published: session poisoned"
            );
            return;
        };
        if let Err(error) = publisher.publish(status) {
            tracing::warn!(
                profile_id = self.spec.profile_id.as_str(),
                %error,
                "Runtime status not published"
            );
        }
    }
}

#[derive(Debug)]
struct SessionState {
    status: RuntimeProfileStatus,
    launch: Option<std::result::Result<OwnedRuntimeProfileObservation, String>>,
    /// Whether nothing of the launch is left running (`Ok(true)` when there
    /// was a process), or why that is not known. Why a process ended belongs
    /// in `status.last_error`: an engine that crashed has still stopped.
    terminal: Option<std::result::Result<bool, String>>,
    worker: Option<JoinHandle<()>>,
    observer: Option<JoinHandle<Result<()>>>,
    terminal_observer: Option<JoinHandle<Result<()>>>,
    observer_error: Option<String>,
    joined: bool,
    // A failed cleanup never releases child custody or permits replacement.
    residual_child: Option<ManagedChild>,
    custody_drain: Option<ChildDrainCompletion>,
    listener: Option<ManagedListenerCustody>,
    #[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
    child_observation_failure: Option<Arc<AtomicBool>>,
}

/// A dropped launch future must not leave its admitted worker running. The
/// guard owns the exact session, so a later generation cannot be stopped.
struct LaunchAdmissionCleanup {
    session: Arc<Session>,
    armed: bool,
}

impl Drop for LaunchAdmissionCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.session.stop.store(true, Ordering::Release);
        self.session.observer_stop.send_replace(true);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let session = self.session.clone();
            handle.spawn(async move {
                if let Err(error) = drain_session(&session).await {
                    tracing::warn!(%error, "Cancelled runtime launch cleanup failed");
                }
            });
        }
    }
}

fn failure(message: impl Into<String>) -> PumasError {
    PumasError::Other(message.into())
}

/// Why this process owner does not launch a provider's binary profile on an
/// operating system (`std::env::consts::OS`), if it does not.
///
/// Every platform supervises the process tree it launches and keeps it from
/// outliving a crashed Pumas:
///
/// - on Linux, a process group whose leader dies with its supervising thread
///   (`PR_SET_PDEATHSIG`);
/// - on Windows, a kill-on-close Job that dies with Pumas;
/// - on macOS, a process group with a member that ends the group when Pumas's
///   end of its pipe closes.
///
/// On top of that, each runtime is qualified per platform:
///
/// - Linux qualifies every binary runtime.
/// - Windows qualifies Torch, ONNX Runtime, trellis.cpp, llama.cpp, Basalt,
///   stable-diffusion.cpp and Strata. Their whole lifecycle rests on the Job:
///   start, listener attribution from the Job's TCP table, and stop and
///   restart by terminating the Job.
/// - macOS (Apple Silicon) qualifies Torch, ONNX Runtime, llama.cpp,
///   stable-diffusion.cpp and Strata.
///
/// A refusal names the supported runtimes. It also says whether the refused
/// runtime is planned for that platform or out of scope there, and why. The
/// table equals each plugin manifest's `variants` (ADR 0014; checked by
/// `platform_table_matches_the_plugin_manifests`).
fn platform_launch_refusal(provider: crate::models::RuntimeProviderId, os: &str) -> Option<String> {
    use crate::models::RuntimeProviderId as Provider;
    let (platform, qualified): (&str, &[Provider]) = match os {
        "linux" => return None,
        "windows" => (
            "Windows",
            &[
                Provider::Torch,
                Provider::OnnxRuntime,
                Provider::TrellisCpp,
                Provider::LlamaCpp,
                Provider::Basalt,
                Provider::SdCpp,
                Provider::Strata,
            ],
        ),
        "macos" => (
            "macOS",
            &[
                Provider::Torch,
                Provider::OnnxRuntime,
                Provider::LlamaCpp,
                Provider::SdCpp,
                Provider::Strata,
            ],
        ),
        other => (other, &[]),
    };
    let name = |provider: Provider| match provider {
        Provider::Torch => "Torch",
        Provider::Ollama => "Ollama",
        Provider::LlamaCpp => "llama.cpp",
        Provider::OnnxRuntime => "ONNX Runtime",
        Provider::Basalt => "Basalt",
        Provider::TrellisCpp => "trellis.cpp",
        Provider::SdCpp => "stable-diffusion.cpp",
        Provider::Strata => "Strata",
        Provider::Vllm => "vLLM",
        Provider::Sglang => "SGLang",
    };
    (!qualified.contains(&provider)).then(|| {
        let supported = if qualified.is_empty() {
            "none".to_string()
        } else {
            qualified
                .iter()
                .map(|provider| name(*provider))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut reason = format!(
            "{} profiles cannot be launched as managed processes on {platform}; the managed \
             runtimes supported there are: {supported}",
            name(provider)
        );
        if let Some(plan) = platform_plan(provider, os) {
            reason.push_str(". ");
            reason.push_str(plan);
        }
        reason
    })
}

/// Whether a runtime refused on a platform is planned there or out of scope,
/// and why. `None` on a platform Pumas does not support at all.
fn platform_plan(provider: crate::models::RuntimeProviderId, os: &str) -> Option<&'static str> {
    use crate::models::RuntimeProviderId as Provider;
    Some(match (provider, os) {
        (Provider::Basalt, "macos") => {
            "Basalt is out of scope on macOS: Basalt publishes no macOS build"
        }
        (Provider::TrellisCpp, "macos") => {
            "trellis.cpp is out of scope on macOS: trellis.cpp publishes no macOS build"
        }
        (Provider::Vllm, "windows") => {
            "vLLM is out of scope on Windows: upstream does not support Windows natively; run \
             Pumas under WSL2, which is Linux to Pumas and runs vLLM"
        }
        (Provider::Vllm, "macos") => {
            "vLLM is out of scope on macOS: upstream builds it there only from source, on the \
             CPU"
        }
        (Provider::Sglang, "windows") => {
            "SGLang is out of scope on Windows: upstream supports Linux with NVIDIA GPUs only"
        }
        (Provider::Sglang, "macos") => {
            "SGLang is out of scope on macOS: upstream supports Linux with NVIDIA GPUs only"
        }
        _ => return None,
    })
}

impl RuntimeProfileProcessOwner {
    pub(crate) fn with_store_lifetime(
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Self {
        Self {
            store_lifetime,
            registry: Mutex::default(),
            status_publisher: None,
        }
    }

    pub(crate) fn with_status_publisher(
        mut self,
        publisher: RuntimeProfileStatusPublisher,
    ) -> Self {
        self.status_publisher = Some(publisher);
        self
    }

    pub(crate) fn ensure_inactive(&self, profile_id: &RuntimeProfileId) -> Result<()> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        if registry.closed {
            return Err(failure("Managed runtime admission is closed"));
        }
        if let Some(session) = registry.sessions.get(profile_id) {
            let state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if state.terminal.is_none()
                || state.residual_child.is_some()
                || session.child_custody.is_active()
                || !state.joined
                || state.observer.is_some()
                || state.terminal_observer.is_some()
            {
                return Err(failure(format!(
                    "Managed runtime profile {} still owns a process or worker",
                    profile_id.as_str()
                )));
            }
        }
        Ok(())
    }

    /// Collect what a process that already ended left behind, so its profile
    /// can be launched or changed again without a stop in between. A running
    /// or stopping process is left alone; `ensure_inactive` still decides.
    pub(crate) async fn settle_ended(&self, profile_id: &RuntimeProfileId) -> Result<()> {
        let session = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?
            .sessions
            .get(profile_id)
            .cloned();
        let Some(session) = session else {
            return Ok(());
        };
        let ended = {
            let state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            session.exit.get().is_some() || state.terminal.is_some()
        };
        if ended {
            if let Err(error) = drain_session(&session).await {
                tracing::warn!(
                    profile_id = profile_id.as_str(),
                    %error,
                    "Ended runtime could not be fully settled"
                );
            }
        }
        Ok(())
    }

    /// Refuse to change a profile while an ended session may have left a
    /// process running: the change could move the PID file that names it.
    pub(crate) fn ensure_settled(&self, profile_id: &RuntimeProfileId) -> Result<()> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        let Some(session) = registry.sessions.get(profile_id) else {
            return Ok(());
        };
        let state = session
            .state
            .lock()
            .map_err(|_| failure("Runtime process session poisoned"))?;
        match &state.terminal {
            Some(Err(reason)) => Err(failure(format!(
                "Managed runtime profile {} may still have a running process: {reason}",
                profile_id.as_str()
            ))),
            _ => Ok(()),
        }
    }

    /// The profile's current launch, as a request sees it that is about to
    /// begin; `None` when Pumas runs no process there. A served model without
    /// an `endpoint` of its own is served by its profile's process.
    pub(crate) fn current_launch(
        &self,
        id: &RuntimeProfileId,
        endpoint: Option<&RuntimeEndpointUrl>,
    ) -> Result<Option<OwnedRuntimeLaunch>> {
        let session = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?
            .sessions
            .get(id)
            .filter(|session| endpoint.is_none_or(|url| url == &session.spec.endpoint_url))
            .cloned();
        // Once a launch has ended, its profile may stand for another server,
        // even on the same address.
        let session = match session {
            Some(session) => {
                let state = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?;
                let ended = session.exit.get().is_some() || state.terminal.is_some();
                drop(state);
                (!ended).then_some(session)
            }
            None => None,
        };
        Ok(session.map(|session| OwnedRuntimeLaunch {
            profile_id: id.clone(),
            generation: session.generation,
            output_length: std::fs::metadata(&session.spec.log_file)
                .map_or(0, |metadata| metadata.len()),
            exit: session.exit.clone(),
        }))
    }

    /// What became of a launch, for a request that lost its connection to it.
    /// How it ended stays known when a later launch has taken its place.
    pub(crate) fn fate(&self, launch: &OwnedRuntimeLaunch) -> Result<OwnedRuntimeFate> {
        let id = &launch.profile_id;
        let observation = self
            .snapshot(id)?
            .filter(|observation| observation.generation == launch.generation);
        let gone = {
            let registry = self
                .registry
                .lock()
                .map_err(|_| failure("Runtime process registry poisoned"))?;
            match registry.sessions.get(id) {
                Some(session) if session.generation == launch.generation => {
                    let state = session
                        .state
                        .lock()
                        .map_err(|_| failure("Runtime process session poisoned"))?;
                    session.stop.load(Ordering::Acquire) || state.terminal.is_some()
                }
                _ => true,
            }
        };
        // Read after `gone`: an exit is recorded before what follows from it.
        if let Some(exit) = launch.exit.get() {
            return Ok(OwnedRuntimeFate::Exited(exit.clone()));
        }
        let Some(observation) = observation.filter(|_| !gone) else {
            return Ok(OwnedRuntimeFate::Stopped);
        };
        // A process on its way out closes its listener before it is reaped.
        Ok(match self.owns_current_listener(id, &observation) {
            Ok(true) => OwnedRuntimeFate::Running,
            Ok(false) | Err(_) => OwnedRuntimeFate::Ending,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) async fn launch(
        &self,
        config: BinaryLaunchConfig,
        spec: RuntimeProfileLaunchSpec,
        model_path: Option<PathBuf>,
        context_size: Option<u32>,
        guard: RuntimeProfileOperationGuard,
    ) -> Result<OwnedRuntimeProfileLaunchReceipt> {
        self.launch_observed(config, spec, model_path, context_size, guard, None)
            .await
    }

    pub(crate) async fn launch_observed(
        &self,
        config: BinaryLaunchConfig,
        spec: RuntimeProfileLaunchSpec,
        model_path: Option<PathBuf>,
        context_size: Option<u32>,
        guard: RuntimeProfileOperationGuard,
        observer: Option<super::router_observer::RouterObserverContext>,
    ) -> Result<OwnedRuntimeProfileLaunchReceipt> {
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (config, spec, model_path, context_size, guard, observer);
            Err(failure(
                "Owned binary runtime profiles are unsupported on this platform",
            ))
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            #[cfg(target_os = "linux")]
            crate::platform::linux_group::ensure_supported().map_err(|e| failure(e.to_string()))?;
            if let Some(reason) = platform_launch_refusal(spec.provider, std::env::consts::OS) {
                return Err(failure(reason));
            }
            let router_models = RouterModelState::for_spec(&spec);
            let session = {
                let mut registry = self
                    .registry
                    .lock()
                    .map_err(|_| failure("Runtime process registry poisoned"))?;
                if registry.closed {
                    return Err(failure("Managed runtime admission is closed"));
                }
                if let Some(previous) = registry.sessions.get(&spec.profile_id) {
                    let state = previous
                        .state
                        .lock()
                        .map_err(|_| failure("Runtime process session poisoned"))?;
                    if state.terminal.is_none()
                        || state.residual_child.is_some()
                        || previous.child_custody.is_active()
                        || !state.joined
                        || state.observer.is_some()
                        || state.terminal_observer.is_some()
                    {
                        return Err(failure(
                            "Managed runtime profile already owns a process or worker",
                        ));
                    }
                }
                registry.generation = registry
                    .generation
                    .checked_add(1)
                    .ok_or_else(|| failure("Runtime generation exhausted"))?;
                let session = Arc::new(Session {
                    store_lifetime: self.store_lifetime.clone(),
                    status_publisher: self.status_publisher.clone(),
                    observer_stop: tokio::sync::watch::channel(false).0,
                    observer_terminal: tokio::sync::watch::channel(None).0,
                    generation: registry.generation,
                    router_models,
                    model_path,
                    context_size,
                    stop: AtomicBool::new(false),
                    exit: Arc::default(),
                    child_custody: crate::platform::managed_child::ManagedChildCustodySlot::new(),
                    state: Mutex::new(SessionState {
                        status: RuntimeProfileStatus {
                            profile_id: spec.profile_id.clone(),
                            state: RuntimeLifecycleState::Starting,
                            endpoint_url: Some(spec.endpoint_url.clone()),
                            pid: None,
                            log_path: config
                                .log_file
                                .as_ref()
                                .map(|p| p.to_string_lossy().into_owned()),
                            last_error: None,
                            runtime_version: Some(config.tag.clone()),
                        },
                        launch: None,
                        terminal: None,
                        worker: None,
                        joined: false,
                        observer: None,
                        terminal_observer: None,
                        observer_error: None,
                        residual_child: None,
                        custody_drain: None,
                        listener: None,
                        #[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
                        child_observation_failure: None,
                    }),
                    spec,
                });
                registry
                    .sessions
                    .insert(session.spec.profile_id.clone(), session.clone());
                session
            };
            let mut cancellation_cleanup = LaunchAdmissionCleanup {
                session: session.clone(),
                armed: true,
            };
            // No await between registration, worker retention and gate release.
            if let Some(observer) = observer {
                let mut state = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?;
                if session.router_models.is_some() {
                    state.observer = Some(observer.spawn(
                        session.spec.clone(),
                        session.generation,
                        session.observer_stop.subscribe(),
                        session.observer_terminal.subscribe(),
                    ));
                } else {
                    state.terminal_observer = Some(observer.spawn_terminal(
                        session.spec.profile_id.clone(),
                        session.generation,
                        session.observer_terminal.subscribe(),
                    ));
                }
            }
            let (start, gate) = std::sync::mpsc::channel();
            let worker_session = session.clone();
            let worker = tokio::task::spawn_blocking(move || {
                if gate.recv().is_ok() {
                    run_worker(&worker_session, config, guard);
                }
            });
            session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?
                .worker = Some(worker);
            start
                .send(())
                .map_err(|_| failure("Runtime process start gate closed"))?;
            #[cfg(all(test, target_os = "linux"))]
            {
                let gate = self.registry.lock().unwrap().launch_reply_gate.clone();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
            }
            loop {
                let launch = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?
                    .launch
                    .clone();
                if let Some(outcome) = launch {
                    let response = LaunchResponse {
                        success: outcome.is_ok(),
                        error: outcome.as_ref().err().cloned(),
                        log_path: Some(session.spec.log_file.to_string_lossy().into_owned()),
                        ready: Some(false),
                    };
                    cancellation_cleanup.armed = false;
                    return Ok(OwnedRuntimeProfileLaunchReceipt {
                        response,
                        observation: outcome.ok(),
                        output_parsers: None,
                    });
                }
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        }
    }

    pub(crate) fn snapshot(
        &self,
        id: &RuntimeProfileId,
    ) -> Result<Option<OwnedRuntimeProfileObservation>> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        registry
            .sessions
            .get(id)
            .map(|session| {
                let state = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?;
                let mut lifecycle = state.status.state;
                if session.stop.load(Ordering::Acquire)
                    && matches!(
                        lifecycle,
                        RuntimeLifecycleState::Starting | RuntimeLifecycleState::Running
                    )
                {
                    lifecycle = RuntimeLifecycleState::Stopping;
                }
                #[cfg(target_os = "linux")]
                if lifecycle == RuntimeLifecycleState::Running {
                    if let Some(pid) = state.status.pid {
                        if crate::platform::linux_group::observe_exit(pid)
                            .map_err(|e| failure(format!("Owned runtime observation failed: {e}")))?
                            .is_some()
                        {
                            lifecycle = RuntimeLifecycleState::Stopping;
                        }
                    }
                }
                #[cfg(not(target_os = "linux"))]
                if lifecycle == RuntimeLifecycleState::Running
                    && state
                        .status
                        .pid
                        .is_some_and(|pid| !crate::platform::process::is_process_alive(pid))
                {
                    lifecycle = RuntimeLifecycleState::Stopping;
                }
                Ok(OwnedRuntimeProfileObservation {
                    generation: session.generation,
                    pid: state.status.pid,
                    state: lifecycle,
                    endpoint_url: session.spec.endpoint_url.clone(),
                    model_path: session.model_path.clone(),
                    context_size: session.context_size,
                })
            })
            .transpose()
    }

    /// The slots the profile's current process was launched with per model,
    /// and the endpoint it listens on; `None` when Pumas runs no process for
    /// the profile.
    pub(crate) fn launched_slots(
        &self,
        id: &RuntimeProfileId,
    ) -> Result<Option<(Option<u32>, RuntimeEndpointUrl)>> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        Ok(registry.sessions.get(id).map(|session| {
            (
                session.spec.parallel_requests,
                session.spec.endpoint_url.clone(),
            )
        }))
    }

    pub(crate) fn owns_current_listener(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
    ) -> Result<bool> {
        Ok(self.with_listener(id, expected, |_| ())?.is_some())
    }

    pub(crate) fn bind_transport_stop(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
    ) -> Result<tokio::sync::watch::Receiver<bool>> {
        self.with_listener(id, expected, |session| session.observer_stop.subscribe())?
            .ok_or_else(|| failure("Runtime endpoint listener is not owned by the admitted child"))
    }

    pub(crate) fn with_running_session<T>(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
        publish: impl FnOnce() -> T,
    ) -> Result<T> {
        self.with_listener(id, expected, |_| publish())?
            .ok_or_else(|| failure("Runtime endpoint listener is not owned by the admitted child"))
    }

    pub(crate) fn begin_router_model_operation(
        self: &Arc<Self>,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
    ) -> Result<OwnedRouterModelOperation> {
        self.with_listener(id, expected, |session| {
            let models = session.router_models.clone().ok_or_else(|| {
                failure("Model operations require an owned llama.cpp router session")
            })?;
            OwnedRouterModelOperation::begin(self.clone(), id.clone(), expected.clone(), models)
        })?
        .ok_or_else(|| failure("Runtime endpoint listener is not owned by the admitted child"))?
    }

    pub(crate) fn unsettled_router_load(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
    ) -> Result<Option<UnsettledRouterLoad>> {
        self.with_listener(id, expected, |session| {
            RouterModelState::unsettled_load(
                session
                    .router_models
                    .as_ref()
                    .ok_or_else(|| failure("Not an owned router"))?,
            )
        })?
        .ok_or_else(|| failure("Owned router listener unavailable"))?
    }

    /// See `RouterModelState::settle_load`.
    pub(crate) fn settle_router_load(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
        load: &UnsettledRouterLoad,
    ) -> Result<bool> {
        self.with_listener(id, expected, |session| {
            RouterModelState::settle_load(
                session
                    .router_models
                    .as_ref()
                    .ok_or_else(|| failure("Not an owned router"))?,
                load,
            )
        })?
        .ok_or_else(|| failure("Owned router listener unavailable"))?
    }

    pub(crate) fn router_observation_preset(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
    ) -> Result<(Vec<u8>, bool, bool)> {
        self.with_listener(id, expected, |session| {
            RouterModelState::observation(
                session
                    .router_models
                    .as_ref()
                    .ok_or_else(|| failure("Not an owned router"))?,
            )
        })?
        .ok_or_else(|| failure("Owned router listener unavailable"))?
    }

    fn with_listener<T>(
        &self,
        id: &RuntimeProfileId,
        expected: &OwnedRuntimeProfileObservation,
        publish: impl FnOnce(&Session) -> T,
    ) -> Result<Option<T>> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        if registry.closed {
            return Err(failure("Managed runtime admission is closed"));
        }
        let session = registry
            .sessions
            .get(id)
            .ok_or_else(|| failure("Managed session is absent"))?;
        let state = session
            .state
            .lock()
            .map_err(|_| failure("Runtime process session poisoned"))?;
        if session.stop.load(Ordering::Acquire)
            || state.status.state != RuntimeLifecycleState::Running
            || session.generation != expected.generation
            || state.status.pid != expected.pid
            || session.model_path != expected.model_path
            || session.context_size != expected.context_size
            || session.spec.endpoint_url != expected.endpoint_url
        {
            return Err(failure(
                "Managed runtime receipt is no longer current and running",
            ));
        }
        #[cfg(target_os = "linux")]
        {
            let pid = state
                .status
                .pid
                .ok_or_else(|| failure("Managed runtime PID is absent"))?;
            if crate::platform::linux_group::observe_exit(pid)
                .map_err(|e| failure(e.to_string()))?
                .is_some()
            {
                return Err(failure("Managed runtime has exited"));
            }
            if !crate::platform::runtime_listener::owns_listener(pid, &session.spec.endpoint_url)
                .map_err(|e| failure(format!("Runtime listener attribution unavailable: {e}")))?
            {
                return Ok(None);
            }
            Ok(Some(publish(session)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let listener = state
                .listener
                .as_ref()
                .ok_or_else(|| failure("Managed runtime listener custody is absent"))?;
            if !listener
                .owns_listener(&session.spec.endpoint_url)
                .map_err(|error| {
                    failure(format!("Runtime listener attribution unavailable: {error}"))
                })?
            {
                return Ok(None);
            }
            Ok(Some(publish(session)))
        }
    }

    pub(crate) fn statuses(&self) -> Result<Vec<RuntimeProfileStatus>> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        registry
            .sessions
            .values()
            .map(|session| {
                session
                    .state
                    .lock()
                    .map(|s| s.status.clone())
                    .map_err(|_| failure("Runtime process session poisoned"))
            })
            .collect()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) async fn stop(&self, id: &RuntimeProfileId) -> Result<bool> {
        match self.stop_with_receipt(id).await? {
            Some((_, result)) => result,
            None => Ok(false),
        }
    }

    pub(crate) async fn stop_with_receipt(
        &self,
        id: &RuntimeProfileId,
    ) -> Result<Option<(OwnedRuntimeProfileObservation, Result<bool>)>> {
        self.stop_matching_with_receipt(id, None, None).await
    }

    /// Stop only the session admitted by a particular launch generation.
    /// A later session for the same profile must remain untouched.
    pub(crate) async fn stop_if_generation_with_receipt(
        &self,
        id: &RuntimeProfileId,
        generation: u64,
    ) -> Result<Option<(OwnedRuntimeProfileObservation, Result<bool>)>> {
        self.stop_matching_with_receipt(id, Some(generation), None)
            .await
    }

    /// Stop the owned session only if it was launched for `model_path`. The
    /// match and the stop request happen under one registry lock, so a
    /// successor launched for another model is never stopped.
    pub(crate) async fn stop_if_model_with_receipt(
        &self,
        id: &RuntimeProfileId,
        model_path: &Path,
    ) -> Result<Option<(OwnedRuntimeProfileObservation, Result<bool>)>> {
        self.stop_matching_with_receipt(id, None, Some(model_path))
            .await
    }

    async fn stop_matching_with_receipt(
        &self,
        id: &RuntimeProfileId,
        expected_generation: Option<u64>,
        expected_model_path: Option<&Path>,
    ) -> Result<Option<(OwnedRuntimeProfileObservation, Result<bool>)>> {
        let session = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?
            .sessions
            .get(id)
            .filter(|session| {
                expected_generation.is_none_or(|expected| session.generation == expected)
                    && expected_model_path
                        .is_none_or(|expected| session.model_path.as_deref() == Some(expected))
            })
            .cloned();
        let Some(session) = session else {
            return Ok(None);
        };
        let receipt = {
            let state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            session.stop.store(true, Ordering::Release);
            session.observer_stop.send_replace(true);
            OwnedRuntimeProfileObservation {
                generation: session.generation,
                pid: state.status.pid,
                state: state.status.state,
                endpoint_url: session.spec.endpoint_url.clone(),
                model_path: session.model_path.clone(),
                context_size: session.context_size,
            }
        };
        Ok(Some((receipt, drain_session(&session).await)))
    }

    pub(crate) fn with_current_generation<T>(
        &self,
        id: &RuntimeProfileId,
        generation: u64,
        publish: impl FnOnce() -> T,
    ) -> Result<Option<T>> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| failure("Runtime process registry poisoned"))?;
        if registry
            .sessions
            .get(id)
            .is_some_and(|session| session.generation == generation)
        {
            Ok(Some(publish()))
        } else {
            Ok(None)
        }
    }

    pub(crate) async fn close_and_drain(&self) -> Result<Vec<(RuntimeProfileId, Result<bool>)>> {
        let sessions = {
            let mut registry = self
                .registry
                .lock()
                .map_err(|_| failure("Runtime process registry poisoned"))?;
            registry.closed = true;
            registry.sessions.values().cloned().collect::<Vec<_>>()
        };
        for session in &sessions {
            let _state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            session.stop.store(true, Ordering::Release);
            session.observer_stop.send_replace(true);
        }
        let mut results = Vec::new();
        for session in sessions {
            results.push((
                session.spec.profile_id.clone(),
                drain_session(&session).await,
            ));
        }
        Ok(results)
    }
}

impl Drop for RuntimeProfileProcessOwner {
    fn drop(&mut self) {
        if let Ok(registry) = self.registry.get_mut() {
            for session in registry.sessions.values() {
                session.stop.store(true, Ordering::Release);
                session.observer_stop.send_replace(true);
            }
        }
    }
}

async fn drain_session(session: &Session) -> Result<bool> {
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    loop {
        let observer = {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if state.observer.as_ref().is_some_and(JoinHandle::is_finished) {
                state.observer.take()
            } else {
                None
            }
        };
        if let Some(observer) = observer {
            let outcome = match observer.await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            if let Err(error) = outcome {
                let mut state = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?;
                state.observer_error = Some(format!("Router observer failed: {error}"));
                state.status.state = RuntimeLifecycleState::Failed;
                drop(state);
                session.publish_status();
            }
        }
        let terminal_observer = {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if state
                .terminal_observer
                .as_ref()
                .is_some_and(JoinHandle::is_finished)
            {
                state.terminal_observer.take()
            } else {
                None
            }
        };
        if let Some(terminal_observer) = terminal_observer {
            let outcome = match terminal_observer.await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            if let Err(error) = outcome {
                let mut state = session
                    .state
                    .lock()
                    .map_err(|_| failure("Runtime process session poisoned"))?;
                state.observer_error = Some(format!("Terminal observer failed: {error}"));
                state.status.state = RuntimeLifecycleState::Failed;
                drop(state);
                session.publish_status();
            }
        }
        let worker = {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if state.worker.as_ref().is_some_and(JoinHandle::is_finished) {
                state.worker.take()
            } else {
                None
            }
        };
        if let Some(worker) = worker {
            // is_finished proves this await cannot leave an unobserved running worker.
            let outcome = worker.await;
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            let failed = outcome.is_err();
            if let Err(error) = outcome {
                state.terminal = Some(Err(format!("Runtime worker failed: {error}")));
                state.status.state = RuntimeLifecycleState::Failed;
                session.observer_stop.send_replace(true);
                session.observer_terminal.send_replace(Some(false));
            }
            state.joined = true;
            drop(state);
            if failed {
                session.publish_status();
            }
        }
        let completion = {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if let Some(child) = state.residual_child.take() {
                // Drop transfers this exact child to the session custody slot.
                drop(child);
            }
            if state.joined
                && state.observer.is_none()
                && state.terminal_observer.is_none()
                && session.child_custody.is_active()
            {
                if let Some(completion) = &state.custody_drain {
                    Some(completion.0.clone())
                } else {
                    let custody = session.child_custody.clone();
                    let worker = session
                        .store_lifetime
                        .spawn_blocking(move || custody.drain(Duration::from_secs(5)));
                    let completion = async move {
                        worker
                            .await
                            .map_err(|error| Arc::new(error.to_string()))?
                            .map_err(|error| Arc::new(error.to_string()))?;
                        Ok(())
                    }
                    .boxed()
                    .shared();
                    state.custody_drain = Some(ChildDrainCompletion(completion.clone()));
                    Some(completion)
                }
            } else {
                None
            }
        };
        if let Some(completion) = completion {
            let result = completion.await;
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            state.custody_drain = None;
            if let Err(error) = result {
                return Err(failure(format!(
                    "Runtime descendant custody remains pending: {error}"
                )));
            }
            state.listener = None;
            state.status.pid = None;
            // The process the worker could not end is gone now.
            state.terminal = Some(Ok(true));
            session.observer_terminal.send_replace(Some(true));
        }
        {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            if state.joined && state.observer.is_none() && state.terminal_observer.is_none() {
                // Nothing of this launch is left; only the process that the
                // PID file names can still run.
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
                if matches!(state.terminal, Some(Err(_)))
                    // Another drain may have joined the worker just now, with
                    // its process still in custody.
                    && state.residual_child.is_none()
                    && !session.child_custody.is_active()
                    && stale_pid_record(&session.spec.pid_file).is_ok()
                {
                    state.terminal = Some(Ok(matches!(state.launch, Some(Ok(_)))));
                }
                if let Some(error) = &state.observer_error {
                    return Err(failure(error.clone()));
                }
                if let Some(result) = &state.terminal {
                    return result.clone().map_err(failure);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(failure(
                "Runtime cleanup remains unobserved; session custody retained",
            ));
        }
        tokio::time::sleep(OBSERVATION_INTERVAL).await;
    }
}

/// Create the PID file exclusively. An existing file is reclaimed only when its
/// record proves the recorded process is gone (a crashed earlier session);
/// otherwise the launch is refused with the reason.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn reserve_pid_file(path: &std::path::Path) -> Result<std::fs::File> {
    let create = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    };
    match create() {
        Ok(file) => return Ok(file),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(failure(format!(
                "Cannot reserve managed runtime PID metadata: {e}"
            )))
        }
    }
    match stale_pid_record(path) {
        Ok(reason) => {
            tracing::info!("Reclaiming stale runtime PID file {path:?}: {reason}");
            crate::platform::process_identity::remove_record(path)
                .map_err(|e| PumasError::io_with_path(e, path))?;
            create().map_err(|e| {
                failure(format!(
                    "Cannot reserve managed runtime PID metadata after reclaiming a stale file: {e}"
                ))
            })
        }
        Err(reason) => Err(failure(format!(
            "Cannot reserve managed runtime PID metadata: an existing PID file is not \
             provably stale ({reason}); stop that process or remove {} if it is not running",
            path.display()
        ))),
    }
}

/// `Ok(reason)` when the PID file's record names no running process,
/// `Err(reason)` when it may still name one.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn stale_pid_record(path: &std::path::Path) -> std::result::Result<String, String> {
    use crate::platform::process_identity::{read_record, verify, IdentityCheck, PidRecord};
    match read_record(path) {
        Ok(None) => Ok("the PID file disappeared".into()),
        Ok(Some(PidRecord::Verified(identity))) => match verify(&identity) {
            IdentityCheck::Gone { reason } => Ok(reason),
            IdentityCheck::Alive => Err(format!(
                "its recorded process {} is still running",
                identity.pid
            )),
            IdentityCheck::Unverifiable { reason } => Err(reason),
        },
        Ok(Some(PidRecord::Unverified { pid: Some(pid), .. }))
            if !crate::platform::process::is_process_alive(pid) =>
        {
            Ok(format!("no process with PID {pid} exists"))
        }
        Ok(Some(PidRecord::Unverified {
            pid: Some(pid),
            reason,
        })) => Err(format!("PID {pid} is running and {reason}")),
        Ok(Some(PidRecord::Unverified { pid: None, .. })) => {
            Err("the PID file does not contain a PID".into())
        }
        Err(e) => Err(format!("the PID file is unreadable: {e}")),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_worker(session: &Session, config: BinaryLaunchConfig, guard: RuntimeProfileOperationGuard) {
    let mut child = None;
    let mut pid_file = None;
    // Why something may still be running after this worker, if it may.
    let mut unsettled: Option<String> = None;
    let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Some(models) = &session.router_models {
            RouterModelState::capture(models)?;
        }
        // Reserve diagnostic metadata without adopting or replacing live state.
        if let Some(parent) = config.pid_file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PumasError::io_with_path(e, parent))?;
        }
        // The refused record may name a process that still runs.
        let mut file = reserve_pid_file(&config.pid_file)
            .inspect_err(|error| unsettled = Some(error.to_string()))?;
        pid_file = Some((
            config.pid_file.clone(),
            file.try_clone()
                .map_err(|e| PumasError::io_with_path(e, &config.pid_file))?,
        ));
        let mut command = Command::new(&config.binary_path);
        if let Some(arg) = &config.command {
            command.arg(arg);
        }
        // Owned children start from an allowlisted environment; the launch
        // configuration's variables are applied on top.
        crate::platform::child_environment::apply_owned_child_environment(&mut command);
        command
            .args(&config.extra_args)
            .envs(&config.env_vars)
            .current_dir(&config.version_dir)
            .stdin(Stdio::null());
        if let Some(path) = &config.log_file {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| PumasError::io_with_path(e, parent))?;
            }
            let file =
                std::fs::File::create(path).map_err(|e| PumasError::io_with_path(e, path))?;
            command
                .stdout(
                    file.try_clone()
                        .map_err(|e| PumasError::io_with_path(e, path))?,
                )
                .stderr(file);
        } else {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        if session.stop.load(Ordering::Acquire) {
            return Err(failure("Runtime launch stopped before process creation"));
        }
        child = Some(
            // This worker thread supervises the child until it is drained.
            ManagedChild::spawn_bound_to_thread(&mut command, session.child_custody.clone())
                .map_err(|e| failure(format!("Runtime spawn failed: {e}")))?,
        );
        // Retain the physical store from the first child effect.
        child
            .as_mut()
            .expect("spawned child")
            .attach_cleanup_lease(Arc::new(session.store_lifetime.clone()));
        let pid = child.as_ref().expect("spawned child").id();
        // The identity lets a later session tell a dead record from a live one.
        match crate::platform::process_identity::capture(pid) {
            Ok(identity) => {
                crate::platform::process_identity::write_identity(&config.pid_file, &identity)
                    .map_err(|e| PumasError::io_with_path(e, &config.pid_file))?
            }
            Err(e) => tracing::warn!("Cannot record identity of runtime process {pid}: {e}"),
        }
        write!(file, "{pid}").map_err(|e| PumasError::io_with_path(e, &config.pid_file))?;
        // The version manager refuses to remove a version a live process
        // still runs from; this names the version the instance started with.
        crate::platform::process_identity::write_runtime_version(&config.pid_file, &config.tag)
            .map_err(|e| PumasError::io_with_path(e, &config.pid_file))?;
        {
            let mut state = session
                .state
                .lock()
                .map_err(|_| failure("Runtime process session poisoned"))?;
            state.status.pid = Some(pid);
            #[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
            {
                state.child_observation_failure = Some(
                    child
                        .as_ref()
                        .expect("owned child")
                        .test_observation_failure_control(),
                );
            }
            state.listener = Some(child.as_ref().expect("owned child").listener_custody());
            state.status.state = RuntimeLifecycleState::Running;
            state.launch = Some(Ok(OwnedRuntimeProfileObservation {
                generation: session.generation,
                pid: Some(pid),
                state: RuntimeLifecycleState::Running,
                endpoint_url: session.spec.endpoint_url.clone(),
                model_path: session.model_path.clone(),
                context_size: session.context_size,
            }));
        }
        session.publish_status();
        drop(guard);
        #[cfg(not(target_os = "linux"))]
        let listener = child.as_ref().expect("owned child").listener_custody();
        loop {
            if let Some(models) = &session.router_models {
                RouterModelState::process_pending(models, |receipt| {
                    if session.stop.load(Ordering::Acquire)
                        || receipt.generation != session.generation
                        || receipt.pid != Some(pid)
                        || receipt.endpoint_url != session.spec.endpoint_url
                        || receipt.context_size != session.context_size
                        || receipt.model_path != session.model_path
                    {
                        return Err(failure(
                            "Managed runtime receipt is no longer current and running",
                        ));
                    }
                    #[cfg(target_os = "linux")]
                    let exited = crate::platform::linux_group::observe_exit(pid)
                        .map_err(|e| failure(e.to_string()))?
                        .is_some();
                    #[cfg(target_os = "linux")]
                    let owned = crate::platform::runtime_listener::owns_listener(
                        pid,
                        &session.spec.endpoint_url,
                    );
                    // An unreaped leader holds its PID; a dead one owns no listener.
                    #[cfg(not(target_os = "linux"))]
                    let exited = !crate::platform::process::is_process_alive(pid);
                    #[cfg(not(target_os = "linux"))]
                    let owned = listener.owns_listener(&session.spec.endpoint_url);
                    if exited
                        || !owned.map_err(|e| {
                            failure(format!("Runtime listener attribution unavailable: {e}"))
                        })?
                    {
                        return Err(failure(
                            "Runtime endpoint listener is not owned by the admitted child",
                        ));
                    }
                    Ok(())
                })?;
            }
            if session.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(status) = child
                .as_mut()
                .expect("owned child")
                .observe_exit()
                .map_err(|e| failure(format!("Runtime exit observation failed: {e}")))?
            {
                let exit = EngineExit::observe(status, config.log_file.as_deref());
                let reason = exit.to_string();
                // One worker observes one exit.
                let _ = session.exit.set(exit);
                return Err(failure(reason));
            }
            std::thread::sleep(OBSERVATION_INTERVAL);
        }
    }));
    let mut error = match execution {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("Managed runtime worker panicked".to_string()),
    };
    if let Ok(mut state) = session.state.lock() {
        state.status.state = RuntimeLifecycleState::Stopping;
    }
    session.observer_stop.send_replace(true);
    if let Some(models) = &session.router_models {
        RouterModelState::reject_pending(models);
    }
    let spawned = child.is_some();
    if let Some(process) = child.as_mut() {
        if let Err(e) = process.terminate_and_drain(Duration::from_secs(5)) {
            error = Some(format!(
                "{}; cleanup failed: {e}",
                error.unwrap_or_default()
            ));
            unsettled = error.clone();
        } else {
            child = None;
        }
    }
    if child.is_none() {
        if let Some((path, owned_file)) = pid_file {
            let cleanup = std::fs::File::open(&path).and_then(|current| {
                if !crate::platform::process::same_file_identity(&owned_file, &current)? {
                    return Err(std::io::Error::other("Runtime PID metadata was replaced"));
                }
                crate::platform::process_identity::remove_record(&path)
            });
            if let Err(e) = cleanup {
                error = Some(format!("Runtime PID metadata cleanup failed: {e}"));
                unsettled = error.clone();
            }
        }
    }
    if let Ok(mut state) = session.state.lock() {
        if state.launch.is_none() {
            state.launch = Some(Err(error
                .clone()
                .unwrap_or_else(|| "Runtime launch stopped".to_string())));
        }
        state.status.state = if error.is_some() {
            RuntimeLifecycleState::Failed
        } else {
            RuntimeLifecycleState::Stopped
        };
        state.status.pid = child.as_ref().map(ManagedChild::id);
        if child.is_none() {
            state.listener = None;
        }
        state.status.last_error = error.clone();
        state.residual_child = child;
        // This receipt reflects completed group cleanup, independently of an
        // unexpected child exit or diagnostic metadata error.
        session
            .observer_terminal
            .send_replace(Some(state.residual_child.is_none()));
        state.terminal = Some(match unsettled {
            Some(reason) => Err(reason),
            None => Ok(spawned),
        });
    }
    // The terminal state (Failed for an exit nobody requested, Stopped after a
    // requested stop) is pushed here, not discovered when status is next read.
    session.publish_status();
}

#[cfg(all(
    test,
    any(target_os = "linux", target_os = "macos", target_os = "windows"),
    not(target_env = "uclibc")
))]
#[path = "process_owner_platform_tests.rs"]
mod platform_tests;

#[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
mod tests {
    use super::*;
    use crate::models::{RuntimePort, RuntimeProviderId, RuntimeProviderMode};
    use crate::runtime_profiles::{RuntimeProfileBinaryLaunchKind, RuntimeProfileLaunchStrategy};
    use std::collections::HashSet;

    struct Fixture {
        owner: Arc<RuntimeProfileProcessOwner>,
        root: tempfile::TempDir,
    }
    impl Fixture {
        fn new() -> Self {
            Self {
                owner: Arc::new(RuntimeProfileProcessOwner::default()),
                root: tempfile::tempdir().unwrap(),
            }
        }
        fn launch(
            &self,
            script: &str,
        ) -> (
            BinaryLaunchConfig,
            RuntimeProfileLaunchSpec,
            RuntimeProfileOperationGuard,
        ) {
            let root = self.root.path();
            let id = RuntimeProfileId::parse("controlled-fixture").unwrap();
            let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:39123").unwrap();
            let spec = RuntimeProfileLaunchSpec {
                profile_id: id.clone(),
                provider: RuntimeProviderId::LlamaCpp,
                provider_mode: RuntimeProviderMode::LlamaCppDedicated,
                launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(
                    RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
                ),
                endpoint_url: endpoint.clone(),
                port: RuntimePort::parse(39123).unwrap(),
                extra_args: vec![],
                env_vars: HashMap::new(),
                parallel_requests: None,
                runtime_dir: root.to_path_buf(),
                pid_file: root.join("runtime.pid"),
                log_file: root.join("runtime.log"),
                health_check_url: endpoint,
                device: Default::default(),
                automatic_placement: true,
                host_slots: Vec::new(),
                preset_choices: Default::default(),
                output_parsers: None,
            };
            let config = BinaryLaunchConfig {
                tag: "fixture".into(),
                version_dir: root.to_path_buf(),
                binary_path: PathBuf::from("/bin/sh"),
                command: None,
                extra_args: vec!["-c".into(), script.into()],
                env_vars: HashMap::new(),
                pid_file: spec.pid_file.clone(),
                log_file: Some(spec.log_file.clone()),
                ready_timeout: Duration::ZERO,
                health_check_url: None,
            };
            let guard = RuntimeProfileOperationGuard {
                profile_id: id.clone(),
                operation_locks: Arc::new(Mutex::new(HashSet::from([id]))),
            };
            (config, spec, guard)
        }
    }
    fn listener_launch(
        fixture: &Fixture,
        address: std::net::SocketAddr,
    ) -> (
        BinaryLaunchConfig,
        RuntimeProfileLaunchSpec,
        RuntimeProfileOperationGuard,
    ) {
        let (mut config, mut spec, guard) = fixture.launch("");
        config.binary_path = std::env::current_exe().unwrap();
        config.extra_args = vec![
            "--exact".into(),
            "runtime_profiles::process_owner::tests::listener_fixture_entry".into(),
            "--nocapture".into(),
        ];
        config
            .env_vars
            .insert("PUMAS_OWNED_LISTENER_FIXTURE".into(), address.to_string());
        spec.endpoint_url = RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap();
        spec.port = RuntimePort::parse(address.port()).unwrap();
        (config, spec, guard)
    }

    #[test]
    fn listener_fixture_entry() {
        let Ok(address) = std::env::var("PUMAS_OWNED_LISTENER_FIXTURE") else {
            return;
        };
        let _listener = std::net::TcpListener::bind(address).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn torchserve_listener_fixture_entry() {
        let Ok(address) = std::env::var("PUMAS_OWNED_LISTENER_FIXTURE") else {
            return;
        };
        let exit_file = std::env::var("PUMAS_OWNED_TORCHSERVE_EXIT_FILE").unwrap();
        let _listener = std::net::TcpListener::bind(address).unwrap();
        while !PathBuf::from(&exit_file).exists() {
            std::thread::sleep(OBSERVATION_INTERVAL);
        }
    }

    async fn wait_for_listener(receipt: &OwnedRuntimeProfileObservation) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if crate::platform::runtime_listener::owns_listener(
                    receipt.pid.unwrap(),
                    &receipt.endpoint_url,
                )
                .unwrap()
                {
                    break;
                }
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        })
        .await
        .unwrap();
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Ok(registry) = self.owner.registry.lock() {
                for session in registry.sessions.values() {
                    session.stop.store(true, Ordering::Release);
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_child_drain_retains_physical_store_after_process_owner_drop() {
        use crate::platform::store_lifetime::{PhysicalStoreLease, StoreLeaseError, StoreLifetime};
        use crate::registry::LibraryRegistry;

        let roots = tempfile::tempdir().unwrap();
        let store = roots.path().join("physical-store");
        std::fs::create_dir(&store).unwrap();
        // Independent registry rows are observations, not the physical lock.
        let first_registry = LibraryRegistry::open_at(&roots.path().join("first.db")).unwrap();
        let second_registry = LibraryRegistry::open_at(&roots.path().join("second.db")).unwrap();
        first_registry
            .register_instance(&store, std::process::id(), 39123)
            .unwrap();
        let original_row = first_registry.get_instance(&store).unwrap().unwrap();
        assert!(second_registry.get_instance(&store).unwrap().is_none());
        let fixture = Fixture {
            owner: Arc::new(RuntimeProfileProcessOwner::with_store_lifetime(
                StoreLifetime::acquire(&store).unwrap(),
            )),
            root: tempfile::tempdir().unwrap(),
        };
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        assert!(receipt.response.success);
        let session = fixture.owner.registry.lock().unwrap().sessions[&id].clone();
        let session_weak = Arc::downgrade(&session);
        let failure_control = session
            .state
            .lock()
            .unwrap()
            .child_observation_failure
            .clone()
            .unwrap();
        let custody = session.child_custody.clone();
        struct FixtureCleanup {
            failure_control: Arc<AtomicBool>,
            custody: Arc<crate::platform::managed_child::ManagedChildCustodySlot>,
            armed: bool,
        }
        impl Drop for FixtureCleanup {
            fn drop(&mut self) {
                if self.armed {
                    self.failure_control.store(false, Ordering::Release);
                    let _ = self.custody.drain(Duration::from_secs(5));
                }
            }
        }
        let mut cleanup = FixtureCleanup {
            failure_control: failure_control.clone(),
            custody: custody.clone(),
            armed: true,
        };
        failure_control.store(true, Ordering::Release);
        let stop_error = fixture.owner.stop(&id).await.unwrap_err().to_string();
        assert!(stop_error.contains("Injected process observation failure"));
        assert!(custody.is_active());
        assert!(custody.has_parked_child());
        drop(session);
        drop(fixture);
        assert!(
            session_weak.upgrade().is_none(),
            "fixture must release all Session lifetime shares"
        );
        assert!(custody.is_active());
        assert!(custody.has_parked_child());

        // One independent, nonblocking physical open. No sleep/retry, registry
        // override, recovery action or PID-derived ownership is used.
        let independent_open = PhysicalStoreLease::try_acquire(&store);
        let retained = matches!(&independent_open, Err(StoreLeaseError::Busy(_)));
        let observed = format!("{independent_open:?}");
        drop(independent_open);
        let surviving_row = first_registry.get_instance(&store).unwrap().unwrap();
        let row_unchanged = original_row.started_at == surviving_row.started_at
            && original_row.connection_token == surviving_row.connection_token;
        let second_still_empty = second_registry.get_instance(&store).unwrap().is_none();

        // Always settle the exact controlled child before a regression assertion
        // can panic. This existing test hook resumes observed drain, not recovery.
        failure_control.store(false, Ordering::Release);
        cleanup.armed = false;
        assert!(custody.drain(Duration::from_secs(5)).unwrap());
        assert!(!custody.is_active());
        assert!(!custody.has_parked_child());
        // A child forked by a parallel test briefly holds an inherited copy of
        // the lock until its exec closes it, so release is awaited (bounded).
        let release_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let after_confirmed_drain = loop {
            let attempt = PhysicalStoreLease::try_acquire(&store);
            if !matches!(&attempt, Err(StoreLeaseError::Busy(_)))
                || std::time::Instant::now() >= release_deadline
            {
                break attempt;
            }
            drop(attempt);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            after_confirmed_drain.is_ok(),
            "confirmed fixture drain did not release physical store: {after_confirmed_drain:?}"
        );
        drop(after_confirmed_drain);
        assert!(row_unchanged);
        assert!(second_still_empty);
        assert!(retained, "unresolved exact child lost physical store exclusion after process/session owner drop; independent open observed {observed}");
    }

    #[tokio::test]
    async fn owned_launch_duplicate_admission_and_observed_stop() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        let result = fixture
            .owner
            .launch(
                config,
                spec,
                Some(PathBuf::from("/fixture/model.gguf")),
                Some(8192),
                guard,
            )
            .await
            .unwrap();
        assert!(result.response.success);
        assert_eq!(result.response.ready, Some(false));
        let identity = fixture.owner.snapshot(&id).unwrap().unwrap();
        assert!(identity.pid.is_some());
        assert_eq!(identity.context_size, Some(8192));
        assert_eq!(
            result.observation.as_ref().unwrap().context_size,
            Some(8192)
        );
        assert_eq!(
            identity.model_path,
            Some(PathBuf::from("/fixture/model.gguf"))
        );
        let (config, spec, guard) = fixture.launch("exit 99");
        assert!(fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .is_err());
        assert_eq!(
            fixture.owner.snapshot(&id).unwrap().unwrap().generation,
            identity.generation
        );
        assert!(fixture.owner.stop(&id).await.unwrap());
        assert!(fixture.owner.stop(&id).await.unwrap());
        assert!(
            crate::platform::linux_group::observe_exit(identity.pid.unwrap()).is_err(),
            "leader reaped only after group cleanup"
        );
        assert!(!crate::platform::linux_group::group_has_live_members(
            i32::try_from(identity.pid.unwrap()).unwrap()
        )
        .unwrap());
        assert!(!fixture.root.path().join("runtime.pid").exists());
        assert_eq!(
            fixture.owner.snapshot(&id).unwrap().unwrap().state,
            RuntimeLifecycleState::Stopped
        );
    }

    #[tokio::test]
    async fn conditional_stop_rejects_another_generation_without_stopping_it() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        assert!(fixture
            .owner
            .stop_if_generation_with_receipt(&id, receipt.generation + 1)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            fixture.owner.snapshot(&id).unwrap().unwrap().generation,
            receipt.generation
        );
        assert_ne!(
            fixture.owner.snapshot(&id).unwrap().unwrap().state,
            RuntimeLifecycleState::Stopping
        );
        assert!(fixture
            .owner
            .stop_if_generation_with_receipt(&id, receipt.generation)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn model_bound_stop_leaves_a_process_launched_for_another_model() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        let successor = PathBuf::from("/fixture/model-b.basalt");
        let receipt = fixture
            .owner
            .launch(config, spec, Some(successor.clone()), None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        // An unload of the earlier model must not stop model B's process.
        assert!(fixture
            .owner
            .stop_if_model_with_receipt(&id, Path::new("/fixture/model-a.basalt"))
            .await
            .unwrap()
            .is_none());
        let current = fixture.owner.snapshot(&id).unwrap().unwrap();
        assert_eq!(current.generation, receipt.generation);
        assert_ne!(current.state, RuntimeLifecycleState::Stopping);
        assert_ne!(current.state, RuntimeLifecycleState::Stopped);
        let (stopped, result) = fixture
            .owner
            .stop_if_model_with_receipt(&id, &successor)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.generation, receipt.generation);
        assert!(result.unwrap());
    }

    #[tokio::test]
    async fn unowned_pid_file_is_preserved_without_signalling() {
        let fixture = Fixture::new();
        let mut unrelated = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid_text = unrelated.id().to_string();
        std::fs::write(fixture.root.path().join("runtime.pid"), &pid_text).unwrap();
        let (config, spec, guard) = fixture.launch("exit 99");
        let id = spec.profile_id.clone();
        let result = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        assert!(!result.response.success);
        assert!(unrelated.try_wait().unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(fixture.root.path().join("runtime.pid")).unwrap(),
            pid_text
        );
        assert!(fixture.owner.stop(&id).await.is_err());
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
    }

    #[tokio::test]
    async fn stale_pid_files_from_a_crashed_session_are_reclaimed() {
        let fixture = Fixture::new();
        let pid_file = fixture.root.path().join("runtime.pid");
        let mut exited = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let identity = crate::platform::process_identity::capture(exited.id()).unwrap();
        exited.kill().unwrap();
        exited.wait().unwrap();
        // A recorded identity whose process is gone, and a bare PID no
        // process holds, are both leftovers of a crashed session.
        let stale: [Box<dyn Fn()>; 2] = [
            Box::new(|| {
                crate::platform::process_identity::write_record(&pid_file, &identity).unwrap()
            }),
            Box::new(|| std::fs::write(&pid_file, "4194303999").unwrap()),
        ];
        for write_stale in stale {
            write_stale();
            let (config, spec, guard) = fixture.launch("sleep 30 & wait");
            let id = spec.profile_id.clone();
            let result = fixture
                .owner
                .launch(config, spec, None, None, guard)
                .await
                .unwrap();
            assert!(result.response.success, "{:?}", result.response.error);
            let running = fixture.owner.snapshot(&id).unwrap().unwrap();
            let pid = running.pid.unwrap();
            assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), pid.to_string());
            assert!(matches!(
                crate::platform::process_identity::read_record(&pid_file).unwrap(),
                Some(crate::platform::process_identity::PidRecord::Verified(_))
            ));
            assert!(fixture.owner.stop(&id).await.unwrap());
            assert!(!pid_file.exists());
            assert!(!crate::platform::process_identity::identity_path(&pid_file).exists());
        }
    }

    #[tokio::test]
    async fn live_recorded_pid_file_still_blocks_launch_with_a_reason() {
        let fixture = Fixture::new();
        let pid_file = fixture.root.path().join("runtime.pid");
        let mut live = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        crate::platform::process_identity::write_record(
            &pid_file,
            &crate::platform::process_identity::capture(live.id()).unwrap(),
        )
        .unwrap();
        let (config, spec, guard) = fixture.launch("exit 0");
        let result = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        let survived = live.try_wait().unwrap().is_none();
        live.kill().unwrap();
        live.wait().unwrap();
        assert!(!result.response.success);
        assert!(result
            .response
            .error
            .as_deref()
            .unwrap()
            .contains("still running"));
        assert!(survived);
        assert!(pid_file.exists());
    }

    #[tokio::test]
    async fn owned_children_do_not_inherit_loader_injection() {
        let fixture = Fixture::new();
        let marker = fixture.root.path().join("environment");
        let (mut config, spec, guard) = fixture.launch(&format!(
            "printf '%s|%s|%s' \"${{LD_PRELOAD-unset}}\" \"${{PUMAS_FIXTURE_EXPLICIT-unset}}\" \"${{PATH:+path}}\" > '{}'; sleep 30",
            marker.display()
        ));
        config
            .env_vars
            .insert("PUMAS_FIXTURE_EXPLICIT".into(), "explicit".into());
        let id = spec.profile_id.clone();
        // The parent's own LD_PRELOAD (if any) must not reach the child.
        let result = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        assert!(result.response.success);
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(std::time::Instant::now() < until, "fixture did not report");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(fixture.owner.stop(&id).await.unwrap());
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "unset|explicit|path"
        );
    }

    #[tokio::test]
    async fn cancelled_launch_waiter_drains_its_admitted_generation() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        fixture.owner.registry.lock().unwrap().launch_reply_gate =
            Some(Arc::new(tokio::sync::Notify::new()));
        let owner = fixture.owner.clone();
        let waiter =
            tokio::spawn(async move { owner.launch(config, spec, None, None, guard).await });
        tokio::time::timeout(Duration::from_secs(3), async {
            while fixture.owner.snapshot(&id).unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        waiter.abort();
        let _ = waiter.await;
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if fixture.owner.ensure_inactive(&id).is_ok() {
                    break;
                }
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        })
        .await
        .unwrap();
        assert!(fixture.owner.snapshot(&id).unwrap().unwrap().pid.is_none());
        {
            let registry = fixture.owner.registry.lock().unwrap();
            let state = registry.sessions[&id].state.lock().unwrap();
            assert!(state.worker.is_none());
            assert!(state.residual_child.is_none());
        }
        fixture.owner.registry.lock().unwrap().launch_reply_gate = None;
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        assert!(receipt.response.success);
        assert!(fixture.owner.stop(&id).await.unwrap());
    }

    #[tokio::test]
    async fn failed_custody_drain_blocks_admission_until_retry_succeeds() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        let id = spec.profile_id.clone();
        fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        assert!(fixture.owner.stop(&id).await.unwrap());
        let session = fixture.owner.registry.lock().unwrap().sessions[&id].clone();
        let generation = session.generation;

        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & wait"]);
        let child = ManagedChild::spawn(&mut command, session.child_custody.clone()).unwrap();
        {
            let mut state = session.state.lock().unwrap();
            state.residual_child = Some(child);
            state.custody_drain = Some(ChildDrainCompletion(
                async { Err(Arc::new("injected drain failure".to_string())) }
                    .boxed()
                    .shared(),
            ));
        }

        assert!(drain_session(&session)
            .await
            .unwrap_err()
            .to_string()
            .contains("injected drain failure"));
        assert!(session.state.lock().unwrap().residual_child.is_none());
        assert!(session.child_custody.is_active());
        assert!(session.child_custody.has_parked_child());
        assert!(fixture.owner.ensure_inactive(&id).is_err());

        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        assert!(fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .is_err());
        assert_eq!(
            fixture.owner.registry.lock().unwrap().sessions[&id].generation,
            generation
        );

        assert!(drain_session(&session).await.unwrap());
        assert!(!session.child_custody.is_active());
        fixture.owner.ensure_inactive(&id).unwrap();
        let (config, spec, guard) = fixture.launch("sleep 30 & wait");
        assert!(
            fixture
                .owner
                .launch(config, spec, None, None, guard)
                .await
                .unwrap()
                .response
                .success
        );
        assert!(fixture.owner.stop(&id).await.unwrap());
    }

    #[tokio::test]
    async fn natural_exit_cleans_descendants_and_counts_as_stopped() {
        let fixture = Fixture::new();
        let (config, spec, guard) = fixture.launch("sleep 30 & exit 7");
        let id = spec.profile_id.clone();
        fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(6), async {
            while fixture.owner.snapshot(&id).unwrap().unwrap().state
                != RuntimeLifecycleState::Failed
            {
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        })
        .await
        .unwrap();
        // The process and its descendant are gone, so the profile has stopped;
        // that it failed, and how, stays in its status.
        assert!(fixture.owner.stop(&id).await.unwrap());
        let status = fixture.owner.statuses().unwrap().remove(0);
        assert_eq!(status.state, RuntimeLifecycleState::Failed);
        assert_eq!(
            status.last_error.as_deref(),
            Some("Managed runtime exited: exit status: 7")
        );
        assert!(fixture.owner.snapshot(&id).unwrap().unwrap().pid.is_none());
        assert!(!fixture.root.path().join("runtime.pid").exists());
    }

    /// The fate of an engine that ends by itself, and that a new launch needs
    /// no stop in between while a running one is still protected.
    #[tokio::test]
    async fn an_ended_engine_says_how_and_makes_way_for_the_next_launch() {
        let fixture = Fixture::new();
        let id = RuntimeProfileId::parse("controlled-fixture").unwrap();
        let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:39123").unwrap();
        let current = || fixture.owner.current_launch(&id, Some(&endpoint)).unwrap();
        assert!(current().is_none());
        fixture.owner.settle_ended(&id).await.unwrap();
        let (config, spec, guard) = fixture.launch(
            // A signal that leaves no core file.
            "echo 'CUDA error: out of memory' >&2; \
             while [ ! -e end ]; do sleep 0.02; done; kill -USR1 $$",
        );
        fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        let crashed = current().unwrap();
        let fate = || fixture.owner.fate(&crashed).unwrap();
        // It runs, but nothing listens on its endpoint.
        assert_eq!(fate(), OwnedRuntimeFate::Ending);
        fixture.owner.settle_ended(&id).await.unwrap();
        assert!(fixture.owner.ensure_inactive(&id).is_err());

        std::fs::write(fixture.root.path().join("end"), "").unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let OwnedRuntimeFate::Exited(exit) = fate() {
                    break exit;
                }
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        })
        .await
        .unwrap();
        assert!(exit.out_of_gpu_memory_during(&OwnedRuntimeLaunch {
            output_length: 0,
            ..crashed.clone()
        }));
        // The profile may come to stand for another server on this address.
        assert!(current().is_none());
        assert!(exit.status.contains("SIGUSR1"), "{}", exit.status);

        fixture.owner.settle_ended(&id).await.unwrap();
        fixture.owner.ensure_inactive(&id).unwrap();
        let (config, spec, guard) = fixture.launch("exec sleep 30");
        assert!(
            fixture
                .owner
                .launch(config, spec, None, None, guard)
                .await
                .unwrap()
                .response
                .success
        );
        // The next launch has a fate of its own.
        let next = current().unwrap();
        let other = RuntimeEndpointUrl::parse("http://127.0.0.1:39124").unwrap();
        let at = |endpoint| fixture.owner.current_launch(&id, endpoint).unwrap();
        assert!(at(Some(&other)).is_none());
        assert!(at(None).is_some());
        assert_eq!(fixture.owner.fate(&next).unwrap(), OwnedRuntimeFate::Ending);
        assert_eq!(fate(), OwnedRuntimeFate::Exited(exit.clone()));
        assert!(fixture.owner.stop(&id).await.unwrap());
        assert_eq!(
            fixture.owner.fate(&next).unwrap(),
            OwnedRuntimeFate::Stopped
        );
        assert_eq!(fate(), OwnedRuntimeFate::Exited(exit));
    }

    #[tokio::test]
    async fn torchserve_natural_exit_invalidates_serving_after_cleanup() {
        use crate::models::{
            RuntimeDeviceMode, ServedModelLoadState, ServedModelStatus, ServingStatusEventKind,
        };
        use crate::serving::ServingService;

        let fixture = Fixture::new();
        let serving = Arc::new(ServingService::with_provider_registry(
            crate::providers::ProviderRegistry::builtin(),
        ));
        let mut updates = serving.subscribe_updates();
        let library = Arc::new(
            crate::model_library::ModelLibrary::new(fixture.root.path().join("library"))
                .await
                .unwrap(),
        );
        let observer = crate::runtime_profiles::router_observer::RouterObserverContext {
            owner: Arc::downgrade(&fixture.owner),
            library,
            serving: serving.clone(),
            liveness: Default::default(),
        };

        let (mut config, mut spec, guard) = listener_launch(&fixture, vacant_address());
        let exit_file = fixture.root.path().join("torchserve.exit");
        spec.provider = RuntimeProviderId::Torch;
        spec.provider_mode = RuntimeProviderMode::TorchServe;
        spec.launch_strategy =
            RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe);
        config.extra_args = vec![
            "--exact".into(),
            "runtime_profiles::process_owner::tests::torchserve_listener_fixture_entry".into(),
            "--nocapture".into(),
        ];
        config.env_vars.insert(
            "PUMAS_OWNED_TORCHSERVE_EXIT_FILE".into(),
            exit_file.to_string_lossy().into_owned(),
        );
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch_observed(config, spec, None, None, guard, Some(observer))
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;

        let session = {
            let registry = fixture.owner.registry.lock().unwrap();
            registry.sessions[&id].clone()
        };
        assert!(session.router_models.is_none());
        assert!(session.state.lock().unwrap().observer.is_none());
        let mut terminal = session.observer_terminal.subscribe();

        let served = ServedModelStatus {
            model_id: "fixture/torch-model".into(),
            model_alias: None,
            provider: RuntimeProviderId::Torch,
            profile_id: id.clone(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: Some(receipt.endpoint_url.clone()),
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        serving
            .record_loaded_model_for_owned_profile(served.clone(), &fixture.owner, &receipt)
            .await
            .unwrap();
        let loaded = updates.recv().await.unwrap();
        assert_eq!(
            loaded.events[0].event_kind,
            ServingStatusEventKind::ModelLoaded
        );
        assert_eq!(loaded.events[0].profile_id.as_ref(), Some(&id));

        let other_profile = RuntimeProfileId::parse("unrelated-profile").unwrap();
        let unrelated = ServedModelStatus {
            model_id: "fixture/unrelated-model".into(),
            model_alias: None,
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: other_profile.clone(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        serving.record_loaded_model(unrelated.clone()).await;
        let _ = updates.recv().await.unwrap();
        let before_exit = serving.status().await.snapshot;
        assert!(before_exit.served_models.contains(&served));
        assert!(before_exit.served_models.contains(&unrelated));

        std::fs::write(&exit_file, "exit").unwrap();
        tokio::time::timeout(Duration::from_secs(6), terminal.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*terminal.borrow(), Some(true));

        let drained = fixture.owner.close_and_drain().await.unwrap();
        assert_eq!(drained.len(), 1);
        assert!(
            drained[0].1.as_ref().is_ok_and(|stopped| *stopped),
            "a server that exited by itself has stopped"
        );
        {
            let state = session.state.lock().unwrap();
            assert!(state.joined);
            assert!(state.worker.is_none());
            assert!(state.residual_child.is_none());
            assert_eq!(state.terminal, Some(Ok(true)));
        }

        let after_cleanup = serving.status().await.snapshot;
        let cleanup_update = updates.try_recv().ok();
        let target_row_removed = !after_cleanup
            .served_models
            .iter()
            .any(|status| status.profile_id == id);
        let target_unload_published = cleanup_update.as_ref().is_some_and(|feed| {
            feed.events.iter().any(|event| {
                event.event_kind == ServingStatusEventKind::ModelUnloaded
                    && event.profile_id.as_ref() == Some(&id)
            })
        });
        assert!(
            target_row_removed && target_unload_published,
            "TorchServe's serving row should be invalidated and publish an unload update after confirmed child cleanup"
        );
        assert!(after_cleanup.served_models.contains(&unrelated));
    }

    #[tokio::test]
    async fn terminal_observer_update_error_survives_cleanup_and_repeated_drain() {
        use crate::serving::ServingService;

        let fixture = Fixture::new();
        let (config, mut spec, guard) = fixture.launch("sleep 30 & wait");
        spec.provider = RuntimeProviderId::Torch;
        spec.provider_mode = RuntimeProviderMode::TorchServe;
        spec.launch_strategy =
            RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe);
        let id = spec.profile_id.clone();
        fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        let session = fixture.owner.registry.lock().unwrap().sessions[&id].clone();
        session.stop.store(true, Ordering::Release);
        session.observer_stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(6), async {
            while !session
                .state
                .lock()
                .unwrap()
                .worker
                .as_ref()
                .unwrap()
                .is_finished()
            {
                tokio::time::sleep(OBSERVATION_INTERVAL).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(*session.observer_terminal.borrow(), Some(true));

        let owner = fixture.owner.clone();
        assert!(std::thread::spawn(move || {
            let _lock = owner.registry.lock().unwrap();
            panic!("poison registry for terminal observer");
        })
        .join()
        .is_err());
        let library = Arc::new(
            crate::model_library::ModelLibrary::new(fixture.root.path().join("library"))
                .await
                .unwrap(),
        );
        let observer = super::super::router_observer::RouterObserverContext {
            owner: Arc::downgrade(&fixture.owner),
            library,
            serving: Arc::new(ServingService::with_provider_registry(
                crate::providers::ProviderRegistry::builtin(),
            )),
            liveness: Default::default(),
        };
        session.state.lock().unwrap().terminal_observer = Some(observer.spawn_terminal(
            id.clone(),
            session.generation,
            session.observer_terminal.subscribe(),
        ));

        let first = drain_session(&session).await.unwrap_err().to_string();
        assert!(first.contains("Terminal observer failed: Runtime process registry poisoned"));
        {
            let state = session.state.lock().unwrap();
            assert_eq!(state.status.state, RuntimeLifecycleState::Failed);
            assert!(state.joined);
            assert!(state.worker.is_none());
            assert!(state.terminal_observer.is_none());
            assert!(state.residual_child.is_none());
        }
        assert_eq!(
            drain_session(&session).await.unwrap_err().to_string(),
            first
        );
    }

    #[tokio::test]
    async fn transport_stop_is_bound_to_exact_owned_listener_generation() {
        let fixture = Fixture::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let (config, spec, guard) = listener_launch(&fixture, address);
        let id = spec.profile_id.clone();
        let original = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&original).await;
        // The instance records the version it runs, for status and for the
        // version manager's removal check.
        assert_eq!(
            crate::platform::process_identity::read_runtime_version(
                &fixture.root.path().join("runtime.pid")
            )
            .unwrap()
            .as_deref(),
            Some("fixture")
        );
        let old_stop = fixture.owner.bind_transport_stop(&id, &original).unwrap();
        assert!(!*old_stop.borrow());
        let mut forged = original.clone();
        forged.generation += 1;
        assert!(fixture.owner.bind_transport_stop(&id, &forged).is_err());
        fixture.owner.stop(&id).await.unwrap();
        assert!(*old_stop.borrow());
        let (config, spec, guard) = listener_launch(&fixture, address);
        let replacement = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&replacement).await;
        let new_stop = fixture
            .owner
            .bind_transport_stop(&id, &replacement)
            .unwrap();
        assert!(!*new_stop.borrow());
        assert!(*old_stop.borrow());
        assert!(fixture.owner.bind_transport_stop(&id, &original).is_err());
        fixture.owner.stop(&id).await.unwrap();
        assert!(*new_stop.borrow());
    }

    #[tokio::test]
    async fn serving_publication_rejects_stopped_and_replaced_receipts() {
        use crate::models::{RuntimeDeviceMode, ServedModelLoadState, ServedModelStatus};
        let fixture = Fixture::new();
        let serving = crate::serving::ServingService::with_provider_registry(
            crate::providers::ProviderRegistry::builtin(),
        );
        let foreign_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = foreign_listener.local_addr().unwrap();
        let (config, mut spec, guard) = fixture.launch("sleep 30");
        spec.endpoint_url = RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap();
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        let status = ServedModelStatus {
            model_id: "fixture/model".into(),
            model_alias: None,
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: id.clone(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        assert!(
            serving
                .record_loaded_model_for_owned_profile(status.clone(), &fixture.owner, &receipt)
                .await
                .is_err(),
            "foreign parent listener cannot supply owned readiness"
        );
        assert!(serving.status().await.snapshot.served_models.is_empty());
        fixture.owner.stop(&id).await.unwrap();
        drop(foreign_listener);
        let (config, spec, guard) = listener_launch(&fixture, address);
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;
        assert_eq!(receipt.context_size, None);
        let mut mismatched_context = receipt.clone();
        mismatched_context.context_size = Some(1024);
        assert!(fixture
            .owner
            .owns_current_listener(&id, &mismatched_context)
            .is_err());
        assert!(serving
            .record_loaded_model_for_owned_profile(
                status.clone(),
                &fixture.owner,
                &mismatched_context
            )
            .await
            .is_err());
        assert!(serving.status().await.snapshot.served_models.is_empty());
        let loaded = serving
            .record_loaded_model_for_owned_profile(status.clone(), &fixture.owner, &receipt)
            .await
            .unwrap();
        assert_eq!(loaded.served_models.len(), 1);
        fixture.owner.stop(&id).await.unwrap();
        assert!(serving
            .record_loaded_model_for_owned_profile(status.clone(), &fixture.owner, &receipt)
            .await
            .is_err());
        assert_eq!(serving.status().await.snapshot, loaded);
        let (config, spec, guard) = listener_launch(&fixture, address);
        let replacement = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        assert_ne!(replacement.generation, receipt.generation);
        wait_for_listener(&replacement).await;
        serving
            .record_loaded_model_for_owned_profile(status.clone(), &fixture.owner, &replacement)
            .await
            .unwrap();
        let successor_snapshot = serving.status().await.snapshot;
        assert!(serving
            .record_profile_unavailable_for_owned_generation(
                &id,
                receipt.generation,
                &fixture.owner
            )
            .await
            .unwrap()
            .is_none());
        assert_eq!(serving.status().await.snapshot, successor_snapshot);
        assert!(serving
            .record_loaded_model_for_owned_profile(status, &fixture.owner, &receipt)
            .await
            .is_err());
        assert_eq!(serving.status().await.snapshot, successor_snapshot);
        fixture.owner.stop(&id).await.unwrap();
    }
    fn router_listener_launch(
        fixture: &Fixture,
        address: std::net::SocketAddr,
    ) -> (
        BinaryLaunchConfig,
        RuntimeProfileLaunchSpec,
        RuntimeProfileOperationGuard,
    ) {
        let (config, mut spec, guard) = listener_launch(fixture, address);
        spec.provider_mode = RuntimeProviderMode::LlamaCppRouter;
        spec.launch_strategy = RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
        );
        std::fs::write(spec.runtime_dir.join("models-preset.ini"), b"version = 1\n[*]\nload-on-startup = false\n[model/a]\nmodel = /a\n[model/b]\nctx-size = 4096\n").unwrap();
        (config, spec, guard)
    }

    fn vacant_address() -> std::net::SocketAddr {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    #[tokio::test]
    async fn router_model_operation_serializes_context_and_retains_immutable_receipt() {
        let fixture = Fixture::new();
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;
        let operation = fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .unwrap();
        assert!(fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .is_err());
        drop(operation);
        let mut operation = fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .unwrap();
        assert!(operation.set_model_context("model/a", 18000).await.unwrap());
        assert!(!operation.set_model_context("model/a", 18000).await.unwrap());
        assert_eq!(fixture.owner.snapshot(&id).unwrap().unwrap(), receipt);
        assert_eq!(std::fs::read_to_string(fixture.root.path().join("models-preset.ini")).unwrap(), "version = 1\n[*]\nload-on-startup = false\n[model/a]\nctx-size = 18000\nmodel = /a\n[model/b]\nctx-size = 4096\n");
        operation.finish().unwrap();
        let operation = fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .unwrap();
        // Stop bypasses the model lease and invalidates its completion proof.
        fixture.owner.stop(&id).await.unwrap();
        assert!(operation.finish().is_err());
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let successor = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&successor).await;
        assert_ne!(receipt.generation, successor.generation);
        assert!(fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .is_err());
        fixture
            .owner
            .begin_router_model_operation(&id, &successor)
            .unwrap()
            .finish()
            .unwrap();
        fixture.owner.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn router_model_operation_external_edit_leaves_uncertain_until_stop() {
        let fixture = Fixture::new();
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;
        let mut operation = fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .unwrap();
        let path = fixture.root.path().join("models-preset.ini");
        let edited = b"[model/a]\nctx-size = 17\n";
        std::fs::write(&path, edited).unwrap();
        assert!(operation.set_model_context("model/a", 18000).await.is_err());
        drop(operation);
        assert!(fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), edited);
        fixture.owner.stop(&id).await.unwrap();
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let successor = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&successor).await;
        fixture
            .owner
            .begin_router_model_operation(&id, &successor)
            .unwrap()
            .finish()
            .unwrap();
        fixture.owner.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn router_model_operation_cancelled_method_cannot_release_pending_command() {
        use std::future::Future;
        let fixture = Fixture::new();
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;
        let (release_command, command_gate) = std::sync::mpsc::channel();
        {
            let registry = fixture.owner.registry.lock().unwrap();
            RouterModelState::set_command_gate(
                registry.sessions[&id].router_models.as_ref().unwrap(),
                command_gate,
            );
        }
        let mut operation = fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .unwrap();
        let mut future = Box::pin(operation.set_model_context("model/a", 18000));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(future.as_mut().poll(&mut context).is_pending());
        drop(future);
        assert!(operation.set_model_context("model/a", 4096).await.is_err());
        assert!(operation.finish().is_err());
        assert!(fixture
            .owner
            .begin_router_model_operation(&id, &receipt)
            .is_err());
        let _ = release_command.send(());
        fixture.owner.stop(&id).await.unwrap();
        assert!(!fixture.root.path().join("runtime.pid").exists());
    }
    #[tokio::test]
    async fn router_observation_fences_cursor_and_preserves_receipts_and_unavailable_rows() {
        use crate::models::{
            ModelServingConfig, RouterCatalogState, RouterObservationState,
            RouterProfileSyncStatus, RuntimeDeviceMode, ServeModelRequest, ServedModelLoadState,
            ServedModelStatus,
        };
        use crate::serving::ServingService;
        let fixture = Fixture::new();
        let (config, spec, guard) = router_listener_launch(&fixture, vacant_address());
        let id = spec.profile_id.clone();
        let receipt = fixture
            .owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap()
            .observation
            .unwrap();
        wait_for_listener(&receipt).await;
        let service =
            ServingService::with_provider_registry(crate::providers::ProviderRegistry::builtin());
        let sync = RouterProfileSyncStatus {
            profile_id: id.clone(),
            generation: receipt.generation,
            observation_state: RouterObservationState::Current,
            catalog_state: RouterCatalogState::Current,
            pending_model_ids: Vec::new(),
            last_error: None,
        };
        let row = ServedModelStatus {
            model_id: "synthetic/external".into(),
            model_alias: Some("external".into()),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: id.clone(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(4096),
            keep_loaded: false,
            endpoint_url: Some(receipt.endpoint_url.clone()),
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        let initial = service.status().await.snapshot.cursor;
        assert!(service
            .publish_router_observation(
                &id,
                &receipt,
                &fixture.owner,
                &initial,
                vec![row.clone()],
                sync.clone()
            )
            .unwrap());
        let sampled = service.status().await.snapshot.cursor;
        let mut changed_row = row.clone();
        changed_row.model_alias = Some("provider-alias".into());
        changed_row.context_size = None;
        changed_row.device_mode = RuntimeDeviceMode::Auto;
        assert!(service
            .publish_router_observation(
                &id,
                &receipt,
                &fixture.owner,
                &sampled,
                vec![changed_row],
                sync.clone()
            )
            .unwrap());
        assert_eq!(
            service.status().await.snapshot.served_models,
            vec![row.clone()]
        );
        let request = ServeModelRequest {
            model_id: "synthetic/pending".into(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: id.clone(),
                device_mode: RuntimeDeviceMode::Cpu,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: Some(8192),
                parallel_requests: None,
                keep_loaded: true,
                model_alias: Some("pending".into()),
            },
        };
        let mut failed_request = request.clone();
        failed_request.model_id = "synthetic/failed".into();
        failed_request.config.model_alias = Some("failed".into());
        let failed_operation = service.begin_load(&failed_request).unwrap();
        failed_operation.finish_failure(crate::models::ModelServeError::non_critical(
            crate::models::ModelServeErrorCode::ProviderLoadFailed,
            "synthetic rejected load",
        ));
        let mut recovered_row = row.clone();
        recovered_row.model_id = failed_request.model_id.clone();
        recovered_row.model_alias = Some("failed".into());
        let failed_cursor = service.status().await.snapshot.cursor;
        assert!(service
            .publish_router_observation(
                &id,
                &receipt,
                &fixture.owner,
                &failed_cursor,
                vec![row.clone(), recovered_row.clone()],
                sync.clone()
            )
            .unwrap());
        let recovered = service.status().await.snapshot;
        assert_eq!(
            recovered
                .served_models
                .iter()
                .filter(|status| status.model_id == failed_request.model_id)
                .collect::<Vec<_>>(),
            vec![&recovered_row]
        );
        let operation = service.begin_load(&request).unwrap();
        assert!(!service
            .publish_router_observation(
                &id,
                &receipt,
                &fixture.owner,
                &sampled,
                Vec::new(),
                sync.clone()
            )
            .unwrap());
        drop(operation);
        let before = service.status().await.snapshot;
        let pending = before
            .served_models
            .iter()
            .find(|row| row.model_id == request.model_id)
            .unwrap()
            .clone();
        assert_eq!(pending.load_state, ServedModelLoadState::Failed);
        assert_eq!(
            pending.last_error.as_ref().unwrap().code,
            crate::models::ModelServeErrorCode::Unknown
        );
        let mut observed_pending = pending.clone();
        observed_pending.load_state = ServedModelLoadState::Loaded;
        assert!(service
            .publish_router_observation(
                &id,
                &receipt,
                &fixture.owner,
                &before.cursor,
                vec![row.clone(), observed_pending],
                sync.clone()
            )
            .unwrap());
        let current = service.status().await.snapshot;
        assert_eq!(
            current
                .served_models
                .iter()
                .filter(|row| row.model_id == request.model_id)
                .collect::<Vec<_>>(),
            vec![&pending]
        );
        assert_eq!(current.endpoint.model_count, 1);
        assert!(service.begin_load(&request).is_err());
        let mut unavailable = sync.clone();
        unavailable.observation_state = RouterObservationState::Unavailable;
        unavailable.last_error = Some("synthetic listener unavailable".into());
        service
            .publish_router_sync(&receipt, &fixture.owner, unavailable.clone())
            .unwrap();
        let unavailable_snapshot = service.status().await.snapshot;
        assert_eq!(unavailable_snapshot.served_models, current.served_models);
        assert_eq!(unavailable_snapshot.endpoint.model_count, 0);
        assert!(service
            .find_served_model(&row.model_id, None, Some(&id))
            .await
            .is_none());
        service
            .publish_router_sync(&receipt, &fixture.owner, unavailable)
            .unwrap();
        assert_eq!(
            service.status().await.snapshot.cursor,
            unavailable_snapshot.cursor
        );
        service
            .publish_router_sync(&receipt, &fixture.owner, sync.clone())
            .unwrap();
        assert!(service
            .find_served_model(&row.model_id, None, Some(&id))
            .await
            .is_some());
        let cursor = service.status().await.snapshot.cursor;
        assert!(service
            .publish_router_observation(&id, &receipt, &fixture.owner, &cursor, Vec::new(), sync)
            .unwrap());
        let final_snapshot = service.status().await.snapshot;
        assert_eq!(final_snapshot.served_models, vec![pending]);
        assert_eq!(final_snapshot.endpoint.model_count, 0);
        fixture.owner.stop(&id).await.unwrap();
        let stopped = RouterProfileSyncStatus {
            profile_id: id.clone(),
            generation: receipt.generation,
            observation_state: RouterObservationState::Unavailable,
            catalog_state: RouterCatalogState::Current,
            pending_model_ids: Vec::new(),
            last_error: Some("synthetic stopped".into()),
        };
        service
            .publish_router_sync(&receipt, &fixture.owner, stopped.clone())
            .unwrap();
        assert_eq!(
            service.status().await.snapshot.router_profiles,
            vec![stopped]
        );
    }

    #[path = "router_observer_tests.rs"]
    mod observer_tests;
}
