//! Internal reconciliation scheduler and scoped reconcile execution.
//!
//! Reconciliation is event-driven and scope-aware:
//! - `AllModels` for full-library checks
//! - `Model(model_id)` for targeted checks
//!
//! The scheduler enforces:
//! - Single-flight per scope
//! - Cooldowns between repeated checks
//! - Dirty-bypass when watcher/app events mark stale state

use std::collections::HashMap;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use futures::FutureExt;
use serde_json::Value;
use tokio::fs;

use crate::config::NetworkConfig;
use crate::error::{PumasError, Result};
use crate::index::ModelIndex;
use crate::model_library::download_store::PersistedDownload;
use crate::model_library::{
    has_download_leftovers, has_importable_model_files, resolve_model_type_with_rules,
    CustodyRefusal, InPlaceImportSpec, ModelLibraryWatcher, ModelMetadata, ModelType,
    MutationTargets, ReclassifyPlacement, RepoFileTree, ANOTHER_MODELS_FOLDER,
};

use super::runtime_tasks::{RuntimeTaskContext, RuntimeTasks};
use super::state::PrimaryState;

/// The subsystems owned by one reconciliation, independent of its requester.
#[derive(Clone)]
struct ReconciliationInputs {
    model_library: Arc<crate::model_library::ModelLibrary>,
    model_importer: crate::model_library::ModelImporter,
    hf_client: Option<Arc<crate::model_library::HuggingFaceClient>>,
    reconciliation: Arc<ReconciliationCoordinator>,
    intent_service: Arc<crate::intent::IntentService>,
    runtime_tasks: RuntimeTasks,
}

impl From<&PrimaryState> for ReconciliationInputs {
    fn from(primary: &PrimaryState) -> Self {
        Self {
            model_library: primary.model_library.clone(),
            model_importer: primary.model_importer.clone(),
            hf_client: primary.hf_client.clone(),
            reconciliation: primary.reconciliation.clone(),
            intent_service: primary.intent_service.clone(),
            runtime_tasks: primary.runtime_tasks.clone(),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum CleanupPhase {
    Entered,
    Finished,
}

#[cfg(test)]
type CleanupObserver = Arc<dyn Fn(CleanupPhase) + Send + Sync>;

pub(crate) const WATCHER_WRITE_SUPPRESSION_TTL: Duration = Duration::from_secs(2);

/// Reconciliation scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ReconcileScope {
    AllModels,
    Model(String),
}

#[derive(Debug, Default)]
struct WatcherChangeSummary {
    model_ids: HashSet<String>,
    requires_full_scope: bool,
}

/// Primary-local registry for short-lived watcher suppressions around
/// internally initiated derived-file writes.
pub(crate) struct WatcherWriteSuppressor {
    ttl: Duration,
    suppressed_paths: StdMutex<HashMap<PathBuf, Instant>>,
}

impl WatcherWriteSuppressor {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            suppressed_paths: StdMutex::new(HashMap::new()),
        }
    }

    pub(crate) fn record(&self, path: PathBuf) {
        let mut suppressed_paths = match self.suppressed_paths.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune_expired_suppressions(&mut suppressed_paths, self.ttl);
        for suppressed_path in expand_suppressed_paths(&path) {
            suppressed_paths.insert(suppressed_path, Instant::now());
        }
    }

    fn should_ignore(&self, path: &Path) -> bool {
        let mut suppressed_paths = match self.suppressed_paths.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune_expired_suppressions(&mut suppressed_paths, self.ttl);
        let candidates = expand_suppressed_paths(path);
        candidates.iter().any(|candidate| {
            suppressed_paths.iter().any(|(suppressed_path, _)| {
                candidate == suppressed_path || candidate.starts_with(suppressed_path)
            })
        })
    }
}

#[derive(Debug, Clone, Default)]
struct ScopeRuntimeState {
    last_checked_instant: Option<Instant>,
    last_checked_rfc3339: Option<String>,
    dirty: bool,
    active_run: Option<ActiveRun>,
}

#[derive(Debug, Default)]
struct ReconciliationState {
    all: ScopeRuntimeState,
    models: HashMap<String, ScopeRuntimeState>,
    desired_retry: DesiredRetryState,
}

#[derive(Debug, Default)]
struct DesiredRetryState {
    attempts: usize,
    scheduled: Option<Arc<RunIdentity>>,
}

const DESIRED_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

impl DesiredRetryState {
    fn schedule(&mut self, needs_retry: bool) -> Option<(Duration, Arc<RunIdentity>)> {
        if !needs_retry {
            *self = Self::default();
            return None;
        }
        if self.scheduled.is_some() || self.attempts >= DESIRED_RETRY_DELAYS.len() {
            return None;
        }
        let delay = DESIRED_RETRY_DELAYS[self.attempts];
        self.attempts += 1;
        let identity = Arc::new(RunIdentity);
        self.scheduled = Some(identity.clone());
        Some((delay, identity))
    }

    fn consume(&mut self, identity: &Arc<RunIdentity>) -> bool {
        if !self
            .scheduled
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, identity))
        {
            return false;
        }
        self.scheduled = None;
        true
    }
}

#[derive(Debug)]
struct RunIdentity;

#[derive(Debug, Clone)]
struct ActiveRun {
    identity: Arc<RunIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReconcileIntent {
    Opportunistic,
    Forced,
}

pub(crate) enum StartOutcome {
    Started(ReconciliationRunToken),
    Clean,
    InFlight,
}

pub(crate) struct ReconciliationRunToken {
    coordinator: Weak<ReconciliationCoordinator>,
    scope: ReconcileScope,
    identity: Arc<RunIdentity>,
    intent: ReconcileIntent,
    finished: bool,
}

impl ReconciliationRunToken {
    pub(crate) async fn finish_success(mut self, completed_at: String) {
        if let Some(coordinator) = self.coordinator.upgrade() {
            coordinator.finish_success_if_current(&self.scope, &self.identity, completed_at);
        }
        self.finished = true;
    }

    pub(crate) async fn finish_failure(mut self) {
        if let Some(coordinator) = self.coordinator.upgrade() {
            coordinator.abandon_if_current(&self.scope, &self.identity);
        }
        self.finished = true;
    }
}

impl Drop for ReconciliationRunToken {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Some(coordinator) = self.coordinator.upgrade() {
            coordinator.abandon_if_current(&self.scope, &self.identity);
        }
    }
}

/// Internal coordinator for throttled, single-flight reconciliation.
pub(crate) struct ReconciliationCoordinator {
    state: StdMutex<ReconciliationState>,
    model_cooldown: Duration,
    all_cooldown: Duration,
    /// One pass waits for the library root's release at a time; deferrals
    /// while it waits are covered by the pass it starts.
    after_release_pending: std::sync::atomic::AtomicBool,
    /// One pass waits for download custody that deferred models to end at a
    /// time; deferrals while it waits join `custody_deferrals`. Set and
    /// cleared under that list's lock, so a deferral either joins a waiter
    /// that will see it or starts its own.
    after_custody_pending: std::sync::atomic::AtomicBool,
    /// For each model deferred by download custody, the targets custody held.
    custody_deferrals: StdMutex<Vec<MutationTargets>>,
    /// Woken when a deferral joins the waiting pass, so it is checked even
    /// if its custody ended before it joined. A wake is kept until taken.
    custody_joined: tokio::sync::Notify,
    /// Custody checks the waiting pass has made.
    #[cfg(test)]
    custody_checks: std::sync::atomic::AtomicUsize,
    /// Replaces the backed-off recheck delays, so a test can exercise them.
    #[cfg(test)]
    custody_recheck_delay: StdMutex<Option<Duration>>,
    /// Library (all-models) passes started, so a test can show none ran.
    #[cfg(test)]
    library_passes_started: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    cleanup_observer: StdMutex<Option<CleanupObserver>>,
}

impl ReconciliationCoordinator {
    pub(crate) fn new(model_cooldown: Duration, all_cooldown: Duration) -> Self {
        Self {
            state: StdMutex::new(ReconciliationState::default()),
            model_cooldown,
            all_cooldown,
            after_release_pending: std::sync::atomic::AtomicBool::new(false),
            after_custody_pending: std::sync::atomic::AtomicBool::new(false),
            custody_deferrals: StdMutex::new(Vec::new()),
            custody_joined: tokio::sync::Notify::new(),
            #[cfg(test)]
            custody_checks: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            custody_recheck_delay: StdMutex::new(None),
            #[cfg(test)]
            library_passes_started: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            cleanup_observer: StdMutex::new(None),
        }
    }

    pub(crate) async fn mark_dirty_all(&self) {
        let mut state = self.lock_state();
        state.all.dirty = true;
        for model_state in state.models.values_mut() {
            model_state.dirty = true;
        }
    }

    pub(crate) async fn mark_dirty_model(&self, model_id: &str) {
        let mut state = self.lock_state();
        let model_state = state.models.entry(model_id.to_string()).or_default();
        model_state.dirty = true;
    }

    pub(crate) async fn try_start(
        self: &Arc<Self>,
        scope: &ReconcileScope,
        intent: ReconcileIntent,
    ) -> StartOutcome {
        let mut state = self.lock_state();
        let blocked = match scope {
            ReconcileScope::AllModels => {
                state.all.active_run.is_some()
                    || state
                        .models
                        .values()
                        .any(|model_state| model_state.active_run.is_some())
            }
            ReconcileScope::Model(model_id) => {
                state.all.active_run.is_some()
                    || state
                        .models
                        .get(model_id)
                        .is_some_and(|model_state| model_state.active_run.is_some())
            }
        };
        if blocked {
            return StartOutcome::InFlight;
        }

        if intent == ReconcileIntent::Opportunistic {
            let should_start = match scope {
                ReconcileScope::AllModels => {
                    should_run(&state.all, self.all_cooldown)
                        || state.models.values().any(has_unreconciled_dirty)
                }
                ReconcileScope::Model(model_id) => state
                    .models
                    .get(model_id)
                    .is_none_or(|model_state| should_run(model_state, self.model_cooldown)),
            };
            if !should_start {
                return StartOutcome::Clean;
            }
        }

        match scope {
            ReconcileScope::AllModels => {
                state.all.dirty = false;
                for model_state in state.models.values_mut() {
                    model_state.dirty = false;
                }
            }
            ReconcileScope::Model(model_id) => {
                state.models.entry(model_id.clone()).or_default().dirty = false;
            }
        }

        let identity = Arc::new(RunIdentity);
        let active_run = ActiveRun {
            identity: identity.clone(),
        };
        match scope {
            ReconcileScope::AllModels => {
                #[cfg(test)]
                self.library_passes_started
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                state.all.active_run = Some(active_run);
            }
            ReconcileScope::Model(model_id) => {
                state.models.entry(model_id.clone()).or_default().active_run = Some(active_run);
            }
        }

        StartOutcome::Started(ReconciliationRunToken {
            coordinator: Arc::downgrade(self),
            scope: scope.clone(),
            identity,
            intent,
            finished: false,
        })
    }

    fn finish_success_if_current(
        &self,
        scope: &ReconcileScope,
        identity: &Arc<RunIdentity>,
        completed_at: String,
    ) {
        let mut state = self.lock_state();
        let is_current = match scope {
            ReconcileScope::AllModels => state
                .all
                .active_run
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.identity, identity)),
            ReconcileScope::Model(model_id) => state
                .models
                .get(model_id)
                .and_then(|model_state| model_state.active_run.as_ref())
                .is_some_and(|active| Arc::ptr_eq(&active.identity, identity)),
        };
        if !is_current {
            return;
        }

        let now = Instant::now();
        match scope {
            ReconcileScope::AllModels => {
                state.all.active_run = None;
                state.all.last_checked_instant = Some(now);
                state.all.last_checked_rfc3339 = Some(completed_at.clone());

                for model_state in state.models.values_mut() {
                    model_state.last_checked_instant = Some(now);
                    model_state.last_checked_rfc3339 = Some(completed_at.clone());
                }
            }
            ReconcileScope::Model(model_id) => {
                let model_state = state.models.entry(model_id.clone()).or_default();
                model_state.active_run = None;
                model_state.last_checked_instant = Some(now);
                model_state.last_checked_rfc3339 = Some(completed_at);
            }
        }
    }

    fn abandon_if_current(&self, scope: &ReconcileScope, identity: &Arc<RunIdentity>) {
        let mut state = self.lock_state();
        match scope {
            ReconcileScope::AllModels => {
                if state
                    .all
                    .active_run
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(&active.identity, identity))
                {
                    state.all.active_run = None;
                    state.all.dirty = true;
                    for model_state in state.models.values_mut() {
                        model_state.dirty = true;
                    }
                }
            }
            ReconcileScope::Model(model_id) => {
                let model_state = state.models.entry(model_id.clone()).or_default();
                if model_state
                    .active_run
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(&active.identity, identity))
                {
                    model_state.active_run = None;
                    model_state.dirty = true;
                }
            }
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ReconciliationState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_custody_deferrals(&self) -> std::sync::MutexGuard<'_, Vec<MutationTargets>> {
        self.custody_deferrals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn has_unreconciled_dirty(scope_state: &ScopeRuntimeState) -> bool {
    scope_state.dirty
}

fn should_run(scope_state: &ScopeRuntimeState, cooldown: Duration) -> bool {
    if has_unreconciled_dirty(scope_state) {
        return true;
    }
    if cooldown.is_zero() {
        return true;
    }
    // Reconciliation is event-driven: run once for a fresh scope, then rerun only after dirty.
    scope_state.last_checked_instant.is_none()
}

/// Schedule a reconciliation if allowed by scheduler rules.
pub(crate) async fn trigger_reconciliation(
    primary: Arc<PrimaryState>,
    scope: ReconcileScope,
    reason: &'static str,
) {
    let run = match primary
        .reconciliation
        .try_start(&scope, ReconcileIntent::Opportunistic)
        .await
    {
        StartOutcome::Started(run) => run,
        StartOutcome::Clean | StartOutcome::InFlight => return,
    };

    // The runtime owner observes failures when there is no waiting requester.
    drop(start_owned_reconciliation(
        primary.as_ref(),
        scope,
        reason,
        run,
    ));
}

/// Await a runtime-owned reconciliation for on-demand read paths.
///
/// Returns `true` if reconciliation ran, `false` if skipped due to cooldown/single-flight.
pub(crate) async fn reconcile_on_demand(
    primary: &PrimaryState,
    scope: ReconcileScope,
    reason: &'static str,
) -> Result<bool> {
    let run = match primary
        .reconciliation
        .try_start(&scope, ReconcileIntent::Opportunistic)
        .await
    {
        StartOutcome::Started(run) => run,
        StartOutcome::Clean | StartOutcome::InFlight => return Ok(false),
    };

    await_reconciliation(start_owned_reconciliation(primary, scope, reason, run)).await?;
    Ok(true)
}

/// Return only relocation facts from this admitted read, without retaining aliases.
pub(crate) async fn reconcile_model_lookup(
    primary: &PrimaryState,
    model_id: &str,
) -> Result<Vec<(String, String)>> {
    let scope = ReconcileScope::Model(model_id.to_string());
    let run = match primary
        .reconciliation
        .try_start(&scope, ReconcileIntent::Forced)
        .await
    {
        StartOutcome::Started(run) => run,
        StartOutcome::InFlight => return Err(PumasError::ModelIndexRefreshInProgress),
        StartOutcome::Clean => {
            return Err(PumasError::Other(
                "Forced model lookup was not admitted".into(),
            ))
        }
    };
    await_reconciliation(start_owned_reconciliation(
        primary,
        scope,
        "api-lookup-model",
        run,
    ))
    .await
}

/// Run a required full-model reconciliation or return a typed conflict when
/// another full/model reconciliation already owns the catalog.
pub(crate) async fn reconcile_required_model_index(
    primary: &PrimaryState,
    reason: &'static str,
) -> Result<()> {
    let scope = ReconcileScope::AllModels;
    let run = match primary
        .reconciliation
        .try_start(&scope, ReconcileIntent::Forced)
        .await
    {
        StartOutcome::Started(run) => run,
        StartOutcome::InFlight => return Err(PumasError::ModelIndexRefreshInProgress),
        StartOutcome::Clean => {
            return Err(PumasError::Other(
                "Forced model index reconciliation was not admitted".to_string(),
            ));
        }
    };

    await_reconciliation(start_owned_reconciliation(primary, scope, reason, run))
        .await
        .map(|_| ())
}

type ReconciliationReceiver = tokio::sync::oneshot::Receiver<Result<Vec<(String, String)>>>;

fn start_owned_reconciliation(
    primary: &PrimaryState,
    scope: ReconcileScope,
    reason: &'static str,
    run: ReconciliationRunToken,
) -> ReconciliationReceiver {
    start_reconciliation_with_inputs(ReconciliationInputs::from(primary), scope, reason, run)
}

fn start_reconciliation_with_inputs(
    inputs: ReconciliationInputs,
    scope: ReconcileScope,
    reason: &'static str,
    run: ReconciliationRunToken,
) -> ReconciliationReceiver {
    let runtime_tasks = inputs.runtime_tasks.clone();
    let started = runtime_tasks.start_repeatable("reconcile local model library", move |context| {
        execute_reconciliation(inputs, scope, reason, run, context)
    });
    match started {
        Ok(result) => result,
        Err(error) => {
            let (completion, result) = tokio::sync::oneshot::channel();
            let _ = completion.send(Err(error));
            result
        }
    }
}

async fn execute_reconciliation(
    inputs: ReconciliationInputs,
    scope: ReconcileScope,
    reason: &'static str,
    run: ReconciliationRunToken,
    context: RuntimeTaskContext,
) -> Result<Vec<(String, String)>> {
    tracing::debug!("Running owned reconciliation: scope={scope:?} reason={reason}");
    let _activity = crate::model_library::library_activity::begin_on(
        crate::model_library::library_activity::LibraryActivity::Scan,
        &inputs.model_library,
    );
    // A background full scan gives way to a user action waiting for the
    // library root, before it starts and again before its intent phase: it
    // ends as a busy root ends it, and runs again after the root's release.
    // A pass that yields before its intent phase is repeated whole once the
    // root is released (a desired-state retry before then finds the root
    // busy and defers again), so it costs a rescan, not a race with the
    // resume.
    let background_full_scan =
        run.intent == ReconcileIntent::Opportunistic && matches!(scope, ReconcileScope::AllModels);
    let yield_to_user = || {
        background_full_scan
            && inputs
                .model_library
                .mutation_authority()
                .is_ok_and(|authority| {
                    crate::model_library::library_activity::should_yield_to_user(authority.root())
                })
    };
    // The token stays outside the caught future until registered effects settle.
    let outcome = AssertUnwindSafe(async {
        if yield_to_user() {
            return Err(PumasError::DownloadRootBusy);
        }
        let changes =
            run_scope(&inputs, &context, &scope, background_full_scan, run.intent).await?;
        if yield_to_user() {
            return Err(PumasError::DownloadRootBusy);
        }
        let needs_retry = inputs.intent_service.reconcile(context.clone()).await?;
        Ok((changes, needs_retry))
    })
    .catch_unwind()
    .await
    .unwrap_or_else(|_| {
        Err(PumasError::Other(
            "Model reconciliation task panicked".into(),
        ))
    });
    let drain = context.drain_nested().await;
    let outcome = match drain {
        Ok(()) => outcome,
        Err(error) => Err(error),
    };
    match outcome {
        Ok((changes, needs_retry)) => {
            run.finish_success(chrono::Utc::now().to_rfc3339()).await;
            schedule_dirty_followup(inputs.clone());
            schedule_desired_retry(inputs, needs_retry);
            Ok(changes)
        }
        Err(PumasError::DownloadRootBusy) if run.intent == ReconcileIntent::Opportunistic => {
            // The mutation authority refuses before acquiring a destructive
            // claim or changing bytes. Busy download custody is a deferred
            // observation, not a failure.
            //
            // Only a held root (or a user action waiting for it) should end
            // a background pass here: a pass records each change download
            // custody refuses and waits for that custody instead
            // (`schedule_after_custody_change`). Custody refusing with the
            // root free would make this wait end at once and rerun the pass.
            run.finish_failure().await;
            schedule_after_root_release(inputs);
            Ok(Vec::new())
        }
        Err(error) => {
            run.finish_failure().await;
            Err(error)
        }
    }
}

/// Give empty space of the library index back to the disk. The instance owns the
/// work, so shutdown waits for it, and nobody else does.
pub(crate) fn start_index_upkeep(
    runtime_tasks: &RuntimeTasks,
    library: &crate::model_library::ModelLibrary,
) {
    let index = library.index().clone();
    let started =
        runtime_tasks.start_repeatable("keep the library index small", move |context| async move {
            let owner = context.clone();
            context
                .run_blocking("shrink the library index", move || {
                    index.keep_file_small(|| owner.owner_is_closing())
                })
                .await
        });
    if let Err(error) = started {
        tracing::debug!(%error, "Library index upkeep was not admitted");
    }
}

/// Admit startup inspection without changing startup behavior for empty stores.
pub(crate) fn start_intent_reconciliation(primary: Arc<PrimaryState>) {
    let inputs = ReconciliationInputs::from(primary.as_ref());
    let runtime_tasks = inputs.runtime_tasks.clone();
    let started = runtime_tasks.start_repeatable(
        "inspect retained intents at startup",
        move |context| async move {
            if !inputs
                .intent_service
                .has_declarations(context.clone())
                .await?
            {
                return Ok(());
            }
            let scope = ReconcileScope::AllModels;
            inputs.reconciliation.mark_dirty_all().await;
            match inputs
                .reconciliation
                .try_start(&scope, ReconcileIntent::Opportunistic)
                .await
            {
                StartOutcome::Started(run) => {
                    execute_reconciliation(inputs, scope, "intent-startup", run, context)
                        .await
                        .map(|_| ())
                }
                StartOutcome::Clean | StartOutcome::InFlight => Ok(()),
            }
        },
    );
    if let Err(error) = started {
        tracing::debug!(%error, "Intent startup reconciliation was not admitted");
    }
}

/// Deliver events that arrived after this run took its snapshot. The existing
/// dirty flags and single-flight coordinator coalesce concurrent follow-ups.
fn schedule_dirty_followup(inputs: ReconciliationInputs) {
    let dirty = {
        let state = inputs.reconciliation.lock_state();
        state.all.dirty || state.models.values().any(has_unreconciled_dirty)
    };
    if !dirty {
        return;
    }
    let runtime_tasks = inputs.runtime_tasks.clone();
    runtime_tasks.spawn(async move {
        let scope = ReconcileScope::AllModels;
        match inputs
            .reconciliation
            .try_start(&scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => {
                drop(start_reconciliation_with_inputs(
                    inputs,
                    scope,
                    "coalesced-dirty-event",
                    run,
                ));
            }
            StartOutcome::Clean | StartOutcome::InFlight => {}
        }
    });
}

/// Re-run the library pass once the download holding the library root
/// releases it, so every model deferred by the busy root is reclassified.
/// A holder in another process gives no release signal, so the existing
/// desired-state retry is armed as well.
fn schedule_after_root_release(inputs: ReconciliationInputs) {
    /// Clears the pending mark when the waiting pass ends, however it ends.
    struct Pending(Arc<ReconciliationCoordinator>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0
                .after_release_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    let Ok(authority) = inputs.model_library.mutation_authority() else {
        return;
    };
    let mut released = authority.root().release_signal();
    // Every deferral arms the bounded desired-state retry (it coalesces while
    // one is scheduled): a holder in another process sends no release, so a
    // waiting pass alone would never run.
    schedule_desired_retry(inputs.clone(), true);
    // A pass already waiting runs everything deferred so far once it starts,
    // including what this deferral left: its follow-up begins after it
    // stops waiting.
    if inputs
        .reconciliation
        .after_release_pending
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let pending = Pending(inputs.reconciliation.clone());
    let runtime_tasks = inputs.runtime_tasks.clone();
    runtime_tasks.spawn(async move {
        let pending = pending;
        loop {
            // A user action waiting for the root goes first; the pass would
            // only defer its models again. The user's wait ends either with
            // it taking the root, which the resumed download then keeps, or
            // with it giving up, so this rechecks.
            if crate::model_library::library_activity::should_yield_to_user(authority.root()) {
                if let Ok(Err(_)) =
                    tokio::time::timeout(std::time::Duration::from_millis(250), released.changed())
                        .await
                {
                    return;
                }
                continue;
            }
            // Subscribed above, so a release between the deferral and this
            // check wakes the wait below instead of being missed.
            match authority.root().try_acquire_execution_grant() {
                Ok(grant) => {
                    drop(grant);
                    break;
                }
                Err(PumasError::DownloadRootBusy) => {
                    if released.changed().await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    tracing::debug!("Deferred reclassification stopped waiting: {error}");
                    return;
                }
            }
        }
        // Cleared before the follow-up is scheduled, so a deferral by that
        // follow-up waits again.
        drop(pending);
        inputs.reconciliation.lock_state().all.dirty = true;
        schedule_dirty_followup(inputs);
    });
}

/// Re-run the library pass once download custody that deferred models ends:
/// their download finishes or is cancelled, a quarantine is resolved, a
/// resolution is confirmed or rejected. Custody is recorded in the download
/// store, so the wait wakes on each publication of that store by this
/// process (and, for another process's changes, on a backed-off timer) and
/// rechecks only the deferred models' custody; nothing runs while it holds.
/// `held` lists, per deferred model, the targets custody refused.
fn schedule_after_custody_change(inputs: ReconciliationInputs, held: Vec<MutationTargets>) {
    /// Ends the waiting pass however it ends: clears the deferrals and the
    /// pending mark together under the list's lock, so a deferral either
    /// joins a waiter that will check it or starts its own. On a normal end
    /// the follow-up pass covers every deferral cleared here.
    struct Pending(Arc<ReconciliationCoordinator>);
    impl Drop for Pending {
        fn drop(&mut self) {
            let mut deferrals = self.0.lock_custody_deferrals();
            deferrals.clear();
            self.0
                .after_custody_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    if held.is_empty() {
        return;
    }
    let Ok(authority) = inputs.model_library.mutation_authority() else {
        return;
    };
    // Subscribed before the first check below, so a change after the
    // refusal is either seen by that check or wakes the wait.
    let mut changed = authority.custody_change_signal();
    {
        let mut deferrals = inputs.reconciliation.lock_custody_deferrals();
        for targets in held {
            if !deferrals.contains(&targets) {
                deferrals.push(targets);
            }
        }
        // A pass already waiting is woken to check this deferral too: its
        // custody may have ended before it joined. Decided under the list's
        // lock, which the waiting pass holds while it stops waiting.
        if inputs
            .reconciliation
            .after_custody_pending
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            inputs.reconciliation.custody_joined.notify_one();
            return;
        }
    }
    let pending = Pending(inputs.reconciliation.clone());
    let runtime_tasks = inputs.runtime_tasks.clone();
    runtime_tasks.spawn(async move {
        let pending = pending;
        let mut rechecks = 0;
        loop {
            let deferrals = inputs.reconciliation.lock_custody_deferrals().clone();
            let held = deferrals.len();
            let still_held = inputs.model_library.custody_still_held(deferrals).await;
            #[cfg(test)]
            inputs
                .reconciliation
                .custody_checks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if still_held.len() < held {
                break;
            }
            // Each wake costs one read of the download store and starts
            // nothing while custody holds. Another process ending custody
            // sends no signal, so the wait also rechecks on a backed-off
            // timer.
            tokio::select! {
                change = changed.changed() => {
                    if change.is_err() {
                        return;
                    }
                }
                () = inputs.reconciliation.custody_joined.notified() => {}
                () = tokio::time::sleep(custody_recheck_delay(&inputs, rechecks)) => rechecks += 1,
            }
        }
        // Ended before the follow-up starts, so what that pass defers waits
        // again; it reclassifies every deferral, released or not, as the
        // whole library is dirty.
        drop(pending);
        inputs.reconciliation.lock_state().all.dirty = true;
        // Started here rather than left to the run in flight: a forced run
        // (a lookup) that then fails starts no follow-up. While a run is in
        // flight this tries again on the same backoff; once the library is
        // clean, another pass has covered the deferrals.
        let mut attempts = 0;
        loop {
            match inputs
                .reconciliation
                .try_start(&ReconcileScope::AllModels, ReconcileIntent::Opportunistic)
                .await
            {
                StartOutcome::Started(run) => {
                    drop(start_reconciliation_with_inputs(
                        inputs,
                        ReconcileScope::AllModels,
                        "download-custody-ended",
                        run,
                    ));
                    return;
                }
                StartOutcome::Clean => return,
                StartOutcome::InFlight => {
                    tokio::time::sleep(custody_recheck_delay(&inputs, attempts)).await;
                    attempts += 1;
                }
            }
        }
    });
}

/// The backed-off delay before the custody wait's `n`th timed retry.
fn custody_recheck_delay(inputs: &ReconciliationInputs, n: usize) -> Duration {
    let delay = DESIRED_RETRY_DELAYS[n.min(DESIRED_RETRY_DELAYS.len() - 1)];
    #[cfg(test)]
    let delay = inputs
        .reconciliation
        .custody_recheck_delay
        .lock()
        .unwrap()
        .unwrap_or(delay);
    #[cfg(not(test))]
    let _ = inputs;
    delay
}

/// One bounded wake re-enters the existing coordinator; it never executes
/// desired work outside the coordinator or owns a separate retry scheduler.
fn schedule_desired_retry(inputs: ReconciliationInputs, needs_retry: bool) {
    let scheduled = {
        let mut state = inputs.reconciliation.lock_state();
        state.desired_retry.schedule(needs_retry)
    };
    let Some(scheduled) = scheduled else { return };
    let runtime_tasks = inputs.runtime_tasks.clone();
    runtime_tasks.spawn(async move {
        tokio::time::sleep(scheduled.0).await;
        {
            let mut state = inputs.reconciliation.lock_state();
            if !state.desired_retry.consume(&scheduled.1) {
                return;
            }
            state.all.dirty = true;
        }
        let scope = ReconcileScope::AllModels;
        match inputs
            .reconciliation
            .try_start(&scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => {
                drop(start_reconciliation_with_inputs(
                    inputs,
                    scope,
                    "desired-state-retry",
                    run,
                ));
            }
            // An active run retains the dirty mark and performs the same
            // desired-state observation before deciding its next bounded wake.
            StartOutcome::Clean | StartOutcome::InFlight => {}
        }
    });
}

async fn await_reconciliation(result: ReconciliationReceiver) -> Result<Vec<(String, String)>> {
    result.await.map_err(|_| {
        PumasError::Other("Model reconciliation ended before reporting its outcome".to_string())
    })?
}

/// Start a cross-platform model-library watcher and route events into reconciliation.
pub(crate) fn start_model_library_watcher(
    primary: Arc<PrimaryState>,
) -> Result<ModelLibraryWatcher> {
    ModelLibraryWatcher::new(
        primary.model_library.library_root(),
        NetworkConfig::FILE_WATCHER_DEBOUNCE,
        model_library_change_callback(
            &primary,
            #[cfg(any(test, feature = "test-support"))]
            None,
        ),
    )
}

pub(crate) fn model_library_change_callback(
    primary: &Arc<PrimaryState>,
    #[cfg(any(test, feature = "test-support"))] before_admission: Option<
        Box<dyn Fn() + Send + Sync>,
    >,
) -> crate::model_library::ChangeCallback {
    // Admission precedes the strong primary upgrade. A native callback rejected
    // after shutdown cannot extend physical exclusion beyond the API's drop.
    let runtime_tasks = primary.runtime_tasks.downgrade();
    let primary_for_watcher = Arc::downgrade(primary);
    Box::new(move |paths| {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &before_admission {
            observer();
        }
        let primary_for_work = primary_for_watcher.clone();
        runtime_tasks.spawn(async move {
            let Some(primary) = primary_for_work.upgrade() else {
                return;
            };
            notify_filesystem_changes(primary, paths).await;
        });
    })
}

fn model_id_from_path(library_root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(library_root).ok()?;
    let components: Vec<String> = rel
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    if components.len() < 3 {
        return None;
    }

    Some(format!(
        "{}/{}/{}",
        components[0], components[1], components[2]
    ))
}

fn is_internal_library_artifact_path(library_root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(library_root) else {
        return false;
    };
    // The prefix reserves staging directories, not payload basenames. Ancestor
    // components and the three model-root positions are directories even after
    // removal. Below a model root, a prefixed leaf can be a published payload;
    // do not hide its Modify/Remove event merely because its name looks internal.
    let mut components = rel.components().enumerate().peekable();
    while let Some((depth, component)) = components.next() {
        if matches!(component, Component::Normal(name) if name.to_string_lossy().starts_with(crate::model_library::TEMP_IMPORT_PREFIX))
            && (depth < 3 || components.peek().is_some() || path.is_dir())
        {
            return true;
        }
    }
    let mut components = rel.components();
    let Some(first) = components.next() else {
        // Root path events are internal noise for our purposes.
        return true;
    };

    let first = match first {
        Component::Normal(value) => value.to_string_lossy().to_lowercase(),
        _ => return true,
    };

    // Migration reports are internal artifacts regardless of nested file paths.
    if first == "migration-reports" {
        return true;
    }
    // Volume registrations, move journals, payload manifests and staging.
    if first == crate::model_library::volumes::LIBRARY_STATE_DIR {
        return true;
    }

    if components.next().is_some() {
        return false;
    }

    matches!(
        first.as_str(),
        "models.db"
            | "models.db-wal"
            | "models.db-shm"
            | "link_registry.json"
            | ".metadata_v2_migration_checkpoint.json"
    )
}

fn model_scope_depth(library_root: &Path, path: &Path) -> Option<usize> {
    let rel = path.strip_prefix(library_root).ok()?;
    Some(
        rel.components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count(),
    )
}

/// Process file-system change notifications from the model watcher.
pub(crate) async fn notify_filesystem_changes(primary: Arc<PrimaryState>, paths: Vec<PathBuf>) {
    let library_root = primary.model_library.library_root().to_path_buf();
    let WatcherChangeSummary {
        model_ids,
        requires_full_scope,
    } = classify_watcher_changes(&library_root, &primary.watcher_write_suppressor, paths);

    if !requires_full_scope && model_ids.is_empty() {
        return;
    }

    if requires_full_scope {
        primary.reconciliation.mark_dirty_all().await;
        trigger_reconciliation(
            primary.clone(),
            ReconcileScope::AllModels,
            "watcher-full-scope-dirty",
        )
        .await;
    }

    for model_id in model_ids {
        primary.reconciliation.mark_dirty_model(&model_id).await;
        trigger_reconciliation(
            primary.clone(),
            ReconcileScope::Model(model_id),
            "watcher-model-dirty",
        )
        .await;
    }
}

fn classify_watcher_changes(
    library_root: &Path,
    suppressor: &WatcherWriteSuppressor,
    paths: Vec<PathBuf>,
) -> WatcherChangeSummary {
    let mut summary = WatcherChangeSummary::default();

    for path in paths {
        if is_internal_library_artifact_path(library_root, &path) || suppressor.should_ignore(&path)
        {
            continue;
        }

        let Some(depth) = model_scope_depth(library_root, &path) else {
            summary.requires_full_scope = true;
            continue;
        };
        if depth < 3 {
            continue;
        }

        if let Some(model_id) = model_id_from_path(library_root, &path) {
            summary.model_ids.insert(model_id);
        } else {
            summary.requires_full_scope = true;
        }
    }

    summary
}

fn expand_suppressed_paths(path: &Path) -> Vec<PathBuf> {
    let mut suppressed = vec![path.to_path_buf()];
    if path.file_name().and_then(|name| name.to_str()) == Some("metadata.json") {
        if let Some(parent) = path.parent() {
            suppressed.push(parent.to_path_buf());
        }
    }
    suppressed
}

fn prune_expired_suppressions(suppressed_paths: &mut HashMap<PathBuf, Instant>, ttl: Duration) {
    suppressed_paths.retain(|_, recorded_at| recorded_at.elapsed() <= ttl);
}

fn infer_in_place_spec(model_dir: PathBuf, model_id: &str) -> InPlaceImportSpec {
    let components: Vec<&str> = model_id.split('/').collect();
    let (model_type, family, official_name) = if components.len() >= 3 {
        (
            Some(components[0].to_string()),
            components[1].to_string(),
            components[2].to_string(),
        )
    } else {
        let fallback_name = model_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        (None, "unknown".to_string(), fallback_name)
    };

    InPlaceImportSpec {
        model_dir,
        official_name,
        family,
        model_type,
        repo_id: None,
        download_request: None,
        known_sha256: None,
        compute_hashes: false,
        expected_files: None,
        pipeline_tag: None,
        huggingface_evidence: None,
        release_date: None,
        download_url: None,
        model_card_json: None,
        license_status: None,
        source_unavailable: None,
    }
}

#[derive(Debug, Clone)]
struct PartialDownloadCandidate {
    model_id: String,
    model_dir: PathBuf,
    repo_id: Option<String>,
    model_type_hint: Option<String>,
    pipeline_tag_hint: Option<String>,
    family: Option<String>,
    official_name: Option<String>,
    expected_files: Vec<String>,
    created_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct PartialModelTypeSelection {
    model_type: Option<String>,
    source: Option<String>,
    confidence: Option<f64>,
    review_reasons: Vec<String>,
}

fn looks_like_reranker_label(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower.contains("reranker") || lower.contains("re-ranker") || lower.contains("text-ranking")
}

fn candidate_looks_like_reranker(candidate: &PartialDownloadCandidate) -> bool {
    looks_like_reranker_label(&candidate.model_id)
        || candidate
            .official_name
            .as_deref()
            .is_some_and(looks_like_reranker_label)
        || candidate
            .repo_id
            .as_deref()
            .is_some_and(looks_like_reranker_label)
}

fn apply_partial_reranker_name_override(
    mut selected: PartialModelTypeSelection,
    candidate: &PartialDownloadCandidate,
) -> PartialModelTypeSelection {
    if selected.model_type.as_deref() != Some("llm") {
        return selected;
    }
    if !candidate_looks_like_reranker(candidate) {
        return selected;
    }

    selected.model_type = Some("reranker".to_string());
    selected.source = Some("download-partial-reranker-name-override".to_string());
    selected.confidence = Some(selected.confidence.unwrap_or(0.0).max(0.55));
    selected
        .review_reasons
        .push("model-type-overridden-by-name-hint".to_string());
    selected
        .review_reasons
        .push("model-type-low-confidence".to_string());
    selected.review_reasons.sort();
    selected.review_reasons.dedup();
    selected
}

fn split_model_id(model_id: &str) -> (Option<String>, Option<String>, Option<String>) {
    let parts: Vec<&str> = model_id.split('/').collect();
    let model_type = parts.first().map(|s| s.to_string());
    let family = parts.get(1).map(|s| s.to_string());
    let cleaned_name = parts.get(2).map(|s| s.to_string());
    (model_type, family, cleaned_name)
}

fn dedupe_sort(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items.dedup();
    items
}

fn expected_files_from_repo_tree(tree: &RepoFileTree) -> Vec<String> {
    let mut files = tree.regular_files.clone();
    files.extend(tree.lfs_files.iter().map(|f| f.filename.clone()));
    dedupe_sort(files)
}

async fn fetch_expected_files_from_hf(
    primary: &ReconciliationInputs,
    repo_id: &str,
) -> Vec<String> {
    let Some(ref client) = primary.hf_client else {
        return Vec::new();
    };
    match client.get_repo_files(repo_id).await {
        Ok(tree) => expected_files_from_repo_tree(&tree),
        Err(err) => {
            tracing::debug!(
                "Reconcile(partial-index): failed HF repo tree lookup for {}: {}",
                repo_id,
                err
            );
            Vec::new()
        }
    }
}

async fn fetch_model_kind_from_hf(primary: &ReconciliationInputs, repo_id: &str) -> Option<String> {
    let client = primary.hf_client.as_ref()?;

    match client.get_model_info(repo_id).await {
        Ok(model) => {
            let kind = model.kind.trim();
            if kind.is_empty() || kind.eq_ignore_ascii_case("unknown") {
                None
            } else {
                Some(kind.to_string())
            }
        }
        Err(err) => {
            tracing::debug!(
                "Reconcile(partial-index): failed HF model info lookup for {}: {}",
                repo_id,
                err
            );
            None
        }
    }
}

fn non_empty_hint(value: Option<String>) -> Option<String> {
    value.and_then(|hint| {
        let trimmed = hint.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_model_type_hint(index: &ModelIndex, hint: Option<&str>) -> Result<Option<String>> {
    let Some(hint) = hint else {
        return Ok(None);
    };
    index.resolve_model_type_hint(hint)
}

fn select_partial_model_type(
    index: &ModelIndex,
    model_dir: &Path,
    path_model_type: Option<&str>,
    pipeline_tag_hint: Option<&str>,
    model_type_hint: Option<&str>,
) -> Result<PartialModelTypeSelection> {
    let normalized_path_hint = normalize_model_type_hint(index, path_model_type)?;
    let normalized_model_type_hint = normalize_model_type_hint(index, model_type_hint)?;

    // Use hard signals + pipeline hints first; avoid forcing a stale request type hint.
    let resolved = resolve_model_type_with_rules(index, model_dir, pipeline_tag_hint, None, None)?;
    if resolved.model_type != ModelType::Unknown {
        return Ok(PartialModelTypeSelection {
            model_type: Some(resolved.model_type.as_str().to_string()),
            source: Some(resolved.source),
            confidence: Some(resolved.confidence),
            review_reasons: resolved.review_reasons,
        });
    }

    if let Some(hint) = normalized_model_type_hint {
        return Ok(PartialModelTypeSelection {
            model_type: Some(hint),
            source: Some("download-partial-model-type-hint".to_string()),
            confidence: Some(0.40),
            review_reasons: vec!["model-type-low-confidence".to_string()],
        });
    }

    if let Some(path_hint) = normalized_path_hint {
        return Ok(PartialModelTypeSelection {
            model_type: Some(path_hint),
            source: Some("download-partial-path-fallback".to_string()),
            confidence: Some(0.30),
            review_reasons: vec!["model-type-low-confidence".to_string()],
        });
    }

    Ok(PartialModelTypeSelection::default())
}

async fn select_partial_model_type_async(
    context: &RuntimeTaskContext,
    index: ModelIndex,
    model_dir: PathBuf,
    path_model_type: Option<String>,
    pipeline_tag_hint: Option<String>,
    model_type_hint: Option<String>,
) -> Result<PartialModelTypeSelection> {
    context
        .run_blocking("select partial model type", move || {
            select_partial_model_type(
                &index,
                &model_dir,
                path_model_type.as_deref(),
                pipeline_tag_hint.as_deref(),
                model_type_hint.as_deref(),
            )
        })
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join partial model-type selection task: {}",
                err
            ))
        })?
}

async fn load_persisted_downloads(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
) -> Vec<PersistedDownload> {
    let persistence = primary
        .hf_client
        .as_ref()
        .and_then(|client| client.persistence().cloned());
    context
        .run_blocking("observe persisted partial downloads", move || {
            persistence
                .map(|persistence| persistence.load_all())
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
}

fn candidate_from_persisted(
    library_root: &Path,
    persisted: &PersistedDownload,
) -> Option<PartialDownloadCandidate> {
    if !persisted.dest_dir.starts_with(library_root) {
        return None;
    }
    let model_id = model_id_from_path(library_root, &persisted.dest_dir)?;
    let (_path_model_type, path_family, _cleaned_name) = split_model_id(&model_id);
    let request = &persisted.download_request;
    let mut expected_files = if !persisted.filenames.is_empty() {
        persisted.filenames.clone()
    } else if !persisted.filename.trim().is_empty() {
        vec![persisted.filename.clone()]
    } else {
        Vec::new()
    };
    expected_files = dedupe_sort(expected_files);

    Some(PartialDownloadCandidate {
        model_id,
        model_dir: persisted.dest_dir.clone(),
        repo_id: Some(persisted.repo_id.clone()),
        model_type_hint: non_empty_hint(request.model_type.clone()),
        pipeline_tag_hint: non_empty_hint(request.pipeline_tag.clone()),
        family: if request.family.trim().is_empty() {
            path_family
        } else {
            Some(request.family.clone())
        },
        official_name: if request.official_name.trim().is_empty() {
            None
        } else {
            Some(request.official_name.clone())
        },
        expected_files,
        created_at: Some(persisted.created_at.clone()),
    })
}

fn candidate_from_interrupted(
    library_root: &Path,
    interrupted: crate::model_library::InterruptedDownload,
) -> Option<PartialDownloadCandidate> {
    if !interrupted.model_dir.starts_with(library_root) {
        return None;
    }
    let model_id = model_id_from_path(library_root, &interrupted.model_dir)?;
    let (_path_model_type, _path_family, cleaned_name) = split_model_id(&model_id);
    let inferred_repo = interrupted.repo_id.or_else(|| {
        cleaned_name
            .as_ref()
            .map(|name| format!("{}/{}", interrupted.family, name))
    });

    Some(PartialDownloadCandidate {
        model_id,
        model_dir: interrupted.model_dir,
        repo_id: inferred_repo,
        model_type_hint: non_empty_hint(interrupted.model_type),
        pipeline_tag_hint: None,
        family: Some(interrupted.family),
        official_name: Some(interrupted.inferred_name),
        expected_files: Vec::new(),
        created_at: None,
    })
}

fn merge_partial_candidates(
    preferred: PartialDownloadCandidate,
    existing: PartialDownloadCandidate,
) -> PartialDownloadCandidate {
    PartialDownloadCandidate {
        model_id: preferred.model_id,
        model_dir: preferred.model_dir,
        repo_id: preferred.repo_id.or(existing.repo_id),
        model_type_hint: preferred.model_type_hint.or(existing.model_type_hint),
        pipeline_tag_hint: preferred.pipeline_tag_hint.or(existing.pipeline_tag_hint),
        family: preferred.family.or(existing.family),
        official_name: preferred.official_name.or(existing.official_name),
        expected_files: if preferred.expected_files.is_empty() {
            existing.expected_files
        } else {
            preferred.expected_files
        },
        created_at: preferred.created_at.or(existing.created_at),
    }
}

fn apply_stable_partial_metadata_timestamps(
    metadata: &mut ModelMetadata,
    existing_metadata: Option<&ModelMetadata>,
    candidate_created_at: Option<&String>,
    now: &str,
) {
    let added_date = existing_metadata
        .and_then(|metadata| metadata.added_date.clone())
        .or_else(|| candidate_created_at.cloned())
        .unwrap_or_else(|| now.to_string());

    let updated_date = existing_metadata
        .and_then(|existing| {
            existing
                .updated_date
                .clone()
                .or_else(|| existing.added_date.clone())
        })
        .unwrap_or_else(|| added_date.clone());

    metadata.added_date = Some(added_date);
    metadata.updated_date = Some(updated_date);
}

fn reuse_existing_partial_lookup_hints(
    candidate: &mut PartialDownloadCandidate,
    existing_metadata: Option<&ModelMetadata>,
) {
    if candidate.expected_files.is_empty() {
        candidate.expected_files = existing_metadata
            .and_then(|metadata| metadata.expected_files.clone())
            .unwrap_or_default();
    }
    if candidate.pipeline_tag_hint.is_none() {
        candidate.pipeline_tag_hint =
            existing_metadata.and_then(|metadata| metadata.pipeline_tag.clone());
    }
}

async fn stage_partial_candidate(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
    mut candidate: PartialDownloadCandidate,
) -> Result<()> {
    let metadata_path = candidate.model_dir.join("metadata.json");
    if path_exists(&metadata_path).await? {
        return Ok(());
    }
    if !path_exists(&candidate.model_dir).await? || !has_download_leftovers(&candidate.model_dir) {
        primary
            .model_library
            .settle_unusable_model(&candidate.model_id, "its download left no unfinished files")?;
        return Ok(());
    }

    let existing_metadata = primary
        .model_library
        .index()
        .get(&candidate.model_id)?
        .and_then(|record| serde_json::from_value::<ModelMetadata>(record.metadata).ok());

    if candidate.expected_files.is_empty() {
        if let Some(ref repo_id) = candidate.repo_id {
            candidate.expected_files = fetch_expected_files_from_hf(primary, repo_id).await;
        }
    }
    if candidate.pipeline_tag_hint.is_none() {
        if let Some(ref repo_id) = candidate.repo_id {
            candidate.pipeline_tag_hint = fetch_model_kind_from_hf(primary, repo_id).await;
        }
    }
    reuse_existing_partial_lookup_hints(&mut candidate, existing_metadata.as_ref());
    candidate.expected_files = dedupe_sort(candidate.expected_files);

    let now = chrono::Utc::now().to_rfc3339();
    let (path_model_type, path_family, path_cleaned_name) = split_model_id(&candidate.model_id);
    let selected_type = select_partial_model_type_async(
        context,
        primary.model_library.index().clone(),
        candidate.model_dir.clone(),
        path_model_type,
        candidate.pipeline_tag_hint.clone(),
        candidate.model_type_hint.clone(),
    )
    .await?;
    let selected_type = apply_partial_reranker_name_override(selected_type, &candidate);
    let family = candidate
        .family
        .clone()
        .or(path_family)
        .unwrap_or_else(|| "unknown".to_string());
    let cleaned_name = path_cleaned_name.unwrap_or_else(|| {
        candidate
            .official_name
            .clone()
            .map(|name| crate::model_library::normalize_name(&name))
            .unwrap_or_else(|| "unknown".to_string())
    });
    let official_name = candidate
        .official_name
        .clone()
        .unwrap_or_else(|| cleaned_name.replace('_', " "));

    let mut metadata = ModelMetadata {
        model_id: Some(candidate.model_id.clone()),
        family: Some(family),
        model_type: selected_type.model_type.clone(),
        official_name: Some(official_name),
        cleaned_name: Some(cleaned_name),
        repo_id: candidate.repo_id.clone(),
        pipeline_tag: candidate.pipeline_tag_hint.clone(),
        expected_files: if candidate.expected_files.is_empty() {
            None
        } else {
            Some(candidate.expected_files.clone())
        },
        match_source: Some("download_partial".to_string()),
        added_date: None,
        updated_date: None,
        pending_online_lookup: Some(candidate.repo_id.is_none()),
        model_type_resolution_source: selected_type.source.clone(),
        model_type_resolution_confidence: selected_type.confidence,
        review_reasons: if selected_type.review_reasons.is_empty() {
            None
        } else {
            Some(selected_type.review_reasons.clone())
        },
        metadata_needs_review: Some(!selected_type.review_reasons.is_empty()),
        ..Default::default()
    };

    if metadata.repo_id.is_some() {
        metadata.match_method = Some("repo_id".to_string());
        metadata.match_confidence = Some(1.0);
    }
    apply_stable_partial_metadata_timestamps(
        &mut metadata,
        existing_metadata.as_ref(),
        candidate.created_at.as_ref(),
        &now,
    );

    primary
        .model_library
        .upsert_index_from_metadata(&candidate.model_dir, &metadata)?;
    Ok(())
}

async fn stage_partial_download_rows(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
) -> Result<()> {
    let library_root = primary.model_library.library_root().to_path_buf();
    let persisted = load_persisted_downloads(primary, context).await;
    let known_dirs: HashSet<PathBuf> = persisted
        .iter()
        .map(|entry| entry.dest_dir.clone())
        .collect();
    let interrupted = primary
        .model_importer
        .find_interrupted_downloads_async(known_dirs)
        .await;

    let mut candidates: HashMap<String, PartialDownloadCandidate> = HashMap::new();

    for entry in &persisted {
        if let Some(candidate) = candidate_from_persisted(&library_root, entry) {
            if path_exists(&candidate.model_dir.join("metadata.json")).await? {
                continue;
            }
            let key = candidate.model_id.clone();
            let merged = if let Some(existing) = candidates.remove(&key) {
                merge_partial_candidates(candidate, existing)
            } else {
                candidate
            };
            candidates.insert(key, merged);
        }
    }

    for item in interrupted {
        if let Some(candidate) = candidate_from_interrupted(&library_root, item) {
            if path_exists(&candidate.model_dir.join("metadata.json")).await? {
                continue;
            }
            let key = candidate.model_id.clone();
            if let Some(existing) = candidates.remove(&key) {
                candidates.insert(key, merge_partial_candidates(existing, candidate));
            } else {
                candidates.insert(key, candidate);
            }
        }
    }

    for candidate in candidates.into_values() {
        stage_partial_candidate(primary, context, candidate).await?;
    }

    Ok(())
}

async fn path_exists(path: &Path) -> Result<bool> {
    fs::try_exists(path)
        .await
        .map_err(|err| PumasError::io_with_path(err, path))
}

async fn parse_download_marker(model_dir: &Path) -> Option<Value> {
    let marker_path = model_dir.join(".pumas_download");
    let text = fs::read_to_string(marker_path).await.ok()?;
    serde_json::from_str(&text).ok()
}

async fn candidate_from_marker(
    model_dir: &Path,
    model_id: &str,
) -> Option<PartialDownloadCandidate> {
    let marker = parse_download_marker(model_dir).await?;
    let (_path_model_type, path_family, _cleaned_name) = split_model_id(model_id);

    let repo_id = marker
        .get("repo_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let family = marker
        .get("family")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(path_family);
    let official_name = marker
        .get("official_name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let model_type = marker
        .get("model_type")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let pipeline_tag = marker
        .get("pipeline_tag")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Some(PartialDownloadCandidate {
        model_id: model_id.to_string(),
        model_dir: model_dir.to_path_buf(),
        repo_id,
        model_type_hint: non_empty_hint(model_type),
        pipeline_tag_hint: non_empty_hint(pipeline_tag),
        family,
        official_name,
        expected_files: Vec::new(),
        created_at: None,
    })
}

async fn stage_partial_download_row_for_model(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
    model_id: &str,
    model_dir: &Path,
) -> Result<()> {
    let persisted = load_persisted_downloads(primary, context).await;
    let mut candidate = persisted
        .iter()
        .find(|entry| entry.dest_dir == model_dir)
        .and_then(|entry| {
            candidate_from_persisted(primary.model_library.library_root(), entry).map(|mut c| {
                c.model_id = model_id.to_string();
                c
            })
        });
    if candidate.is_none() {
        candidate = candidate_from_marker(model_dir, model_id).await;
    }
    let mut candidate = candidate.unwrap_or_else(|| {
        let (_model_type, family, cleaned_name) = split_model_id(model_id);
        PartialDownloadCandidate {
            model_id: model_id.to_string(),
            model_dir: model_dir.to_path_buf(),
            repo_id: None,
            model_type_hint: None,
            pipeline_tag_hint: None,
            family,
            official_name: cleaned_name,
            expected_files: Vec::new(),
            created_at: None,
        }
    });

    if candidate.expected_files.is_empty() {
        if let Some(entry) = persisted.iter().find(|entry| entry.dest_dir == model_dir) {
            candidate.expected_files = if !entry.filenames.is_empty() {
                entry.filenames.clone()
            } else if !entry.filename.trim().is_empty() {
                vec![entry.filename.clone()]
            } else {
                Vec::new()
            };
        }
    }

    stage_partial_candidate(primary, context, candidate).await
}

fn is_non_fatal_adoption_error(message: &str) -> bool {
    message.contains("No model files found in directory")
        || message.contains("Incomplete shard set")
        || message.contains("Missing shard")
}

fn is_non_fatal_reclassify_error(error: &PumasError) -> bool {
    matches!(
        error,
        PumasError::Io { source: Some(source), .. }
            if source.kind() == std::io::ErrorKind::AlreadyExists
    )
}

/// `defers_custody`: a background pass defers a model download custody
/// holds and waits for that custody to end; a caller that asked for the
/// model gets the refusal.
async fn reconcile_model_scope(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
    model_id: &str,
    defers_custody: bool,
) -> Result<Vec<(String, String)>> {
    let model_dir = primary.model_library.library_root().join(model_id);

    if !path_exists(&model_dir).await? {
        primary
            .model_library
            .settle_unfound_model_id(model_id)
            .await?;
        return Ok(Vec::new());
    }

    if path_exists(&model_dir.join("metadata.json")).await? {
        let library = primary.model_library.clone();
        let (scope_id, scope_dir) = (model_id.to_string(), model_dir.clone());
        match context
            .run_blocking("check whose folder a model has", move || {
                library.refuse_another_models_folder(&scope_id, &scope_dir)
            })
            .await?
        {
            Err(PumasError::Validation { field, message }) if field == ANOTHER_MODELS_FOLDER => {
                tracing::warn!(model_id, message, "Reconcile(model): left as it is");
                primary.model_library.settle_unusable_model(
                    model_id,
                    "the folder of another model took its place",
                )?;
                return Ok(Vec::new());
            }
            outcome => outcome?,
        }
        if primary
            .model_library
            .model_scope_is_current(&model_dir)
            .await?
        {
            return Ok(Vec::new());
        }
        primary.model_library.index_model_dir(&model_dir).await?;
        if primary
            .model_library
            .index()
            .get(model_id)?
            .is_some_and(|record| {
                record
                    .metadata
                    .get("import_publication")
                    .is_some_and(|value| !value.is_null())
                    && !crate::models::copied_import_ready_value(&record.metadata)
            })
        {
            // Discovery can retain terminal Pending diagnostics. That is not
            // permission to edit/reclassify the producer-owned publication.
            return Ok(Vec::new());
        }
        let refusal = CustodyRefusal::default();
        let replacement = match primary
            .model_library
            .reclassify_model_noting(model_id, ReclassifyPlacement::KeepBucket, &refusal)
            .await
        {
            Ok(replacement) => replacement,
            // Download custody refused the change after it held the root.
            // The root's release does not end that, so a background pass
            // waits for the custody to end instead of for the release. A
            // caller that asked for this model (a lookup) is told it is busy.
            Err(PumasError::DownloadRootBusy)
                if defers_custody && refusal.held_targets().is_some() =>
            {
                tracing::debug!(
                    "Reconcile(model): download custody holds {}; reclassified once that custody ends",
                    model_id
                );
                schedule_after_custody_change(
                    primary.clone(),
                    refusal.held_targets().into_iter().collect(),
                );
                None
            }
            Err(err) => {
                let message = err.to_string();
                if is_non_fatal_reclassify_error(&err) {
                    tracing::debug!(
                        "Reconcile(model): skipping reclassify collision for {}: {}",
                        model_id,
                        message
                    );
                } else {
                    return Err(err);
                }
                None
            }
        };
        return Ok(replacement
            .into_iter()
            .map(|id| (model_id.to_string(), id))
            .collect());
    }

    if has_download_leftovers(&model_dir) {
        // Partial downloads are indexed directly in SQLite as source-of-truth rows,
        // even when metadata.json is absent.
        stage_partial_download_row_for_model(primary, context, model_id, &model_dir).await?;
        return Ok(Vec::new());
    }
    if !has_importable_model_files(&model_dir) {
        // Empty/non-model directory under library layout.
        primary
            .model_library
            .settle_unfound_model_id(model_id)
            .await?;
        return Ok(Vec::new());
    }

    // Directory exists but metadata is missing: attempt in-place adoption for this scope.
    let spec = infer_in_place_spec(model_dir.clone(), model_id);
    let refusal = CustodyRefusal::default();
    let import_result = match primary
        .model_importer
        .import_in_place_noting(&spec, &refusal)
        .await
    {
        Ok(import_result) => import_result,
        // As for a reclassification above: a background pass waits for the
        // custody to end, not for the root's release.
        Err(PumasError::DownloadRootBusy) if defers_custody && refusal.held_targets().is_some() => {
            tracing::debug!(
                "Reconcile(model): download custody holds {}; adopted once that custody ends",
                model_id
            );
            schedule_after_custody_change(
                primary.clone(),
                refusal.held_targets().into_iter().collect(),
            );
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    if !import_result.success {
        let message = import_result
            .error
            .unwrap_or_else(|| "model reconcile adoption failed".to_string());
        if is_non_fatal_adoption_error(&message) {
            primary
                .model_library
                .settle_unusable_model(model_id, &message)?;
            return Ok(Vec::new());
        }
        return Err(PumasError::Other(message));
    }

    let mut changes = Vec::new();
    if let Some(adopted_id) = import_result.model_id {
        let refusal = CustodyRefusal::default();
        match primary
            .model_library
            .reclassify_model_noting(&adopted_id, ReclassifyPlacement::KeepBucket, &refusal)
            .await
        {
            Ok(Some(replacement)) => changes.push((adopted_id, replacement)),
            Ok(None) => {}
            Err(PumasError::DownloadRootBusy)
                if defers_custody && refusal.held_targets().is_some() =>
            {
                schedule_after_custody_change(
                    primary.clone(),
                    refusal.held_targets().into_iter().collect(),
                );
            }
            Err(error) => return Err(error),
        }
    }
    Ok(changes)
}

/// `yields`: a background scan gives way to a user action waiting for the
/// library root; a user-requested one does not. `intent`: an opportunistic
/// model pass defers a model download custody holds; a forced one (a
/// lookup) reports the refusal.
async fn run_scope(
    primary: &ReconciliationInputs,
    context: &RuntimeTaskContext,
    scope: &ReconcileScope,
    yields: bool,
    intent: ReconcileIntent,
) -> Result<Vec<(String, String)>> {
    match scope {
        ReconcileScope::AllModels => {
            // A background pass leaves a duplicate group download custody
            // holds for the custody wait. A requested one (a rebuild) still
            // fails on it, as the public cleanup does.
            let cleanup_defers_custody = intent == ReconcileIntent::Opportunistic;
            // An orphan download custody holds is adopted once that custody
            // ends; the custody wait below covers it with the pass's other
            // custody deferrals.
            let mut orphan_custody_held = Vec::new();
            let orphan_result = primary
                .model_importer
                .adopt_orphans_noting(false, &mut orphan_custody_held)
                .await;
            if !orphan_result.errors.is_empty() {
                tracing::warn!(
                    "Reconcile(all): orphan adoption had {} errors",
                    orphan_result.errors.len()
                );
            }

            // A background scan does not start its cleanup pass, which holds
            // the root throughout, while a user action waits for the root; it
            // ends as a busy root ends it and runs again after the release.
            if yields
                && primary
                    .model_library
                    .mutation_authority()
                    .is_ok_and(|authority| {
                        crate::model_library::library_activity::should_yield_to_user(
                            authority.root(),
                        )
                    })
            {
                return Err(PumasError::DownloadRootBusy);
            }
            // A duplicate group download custody holds is left for the
            // custody wait, like a model it holds: failing the pass on it
            // would wait for a root release that cannot end the custody.
            let (pre_cleanup, cleanup_custody_held) = context
                .run_blocking("reconcile duplicate cleanup before reclassification", {
                    let library = primary.model_library.clone();
                    #[cfg(test)]
                    let observer = primary
                        .reconciliation
                        .cleanup_observer
                        .lock()
                        .unwrap()
                        .take();
                    move || {
                        #[cfg(test)]
                        if let Some(ref observer) = observer {
                            observer(CleanupPhase::Entered);
                        }
                        let mut custody_held = Vec::new();
                        let result = library
                            .cleanup_duplicate_repo_entries_noting(
                                cleanup_defers_custody.then_some(&mut custody_held),
                            )
                            .map(|report| (report, custody_held));
                        #[cfg(test)]
                        if let Some(ref observer) = observer {
                            observer(CleanupPhase::Finished);
                        }
                        result
                    }
                })
                .await
                .map_err(|err| {
                    PumasError::Other(format!(
                        "Failed to join duplicate repo cleanup task: {}",
                        err
                    ))
                })??;
            if pre_cleanup.duplicate_repo_groups > 0 {
                tracing::info!(
                    "Reconcile(all): pre-reclassify duplicate cleanup groups={}, removed={}, unresolved_groups={}, normalized_ids={}",
                    pre_cleanup.duplicate_repo_groups,
                    pre_cleanup.removed_duplicate_dirs,
                    pre_cleanup.unresolved_duplicate_groups,
                    pre_cleanup.normalized_metadata_ids
                );
            }

            let crate::model_library::ScanReclassification {
                result: reclassify,
                waits_for_root,
                mut custody_held,
            } = primary
                .model_library
                .reclassify_all_models_for_scan(yields)
                .await?;
            let custody_deferred_models = custody_held.len();
            custody_held.extend(orphan_custody_held);
            custody_held.extend(cleanup_custody_held);
            if !reclassify.errors.is_empty() {
                tracing::warn!(
                    "Reconcile(all): reclassify had {} errors",
                    reclassify.errors.len()
                );
            }
            // A user action waiting for the library goes first: the cleanup
            // is left to the pass that runs after the root's release.
            let yields_to_user = yields
                && !reclassify.deferred.is_empty()
                && primary
                    .model_library
                    .mutation_authority()
                    .is_ok_and(|authority| {
                        crate::model_library::library_activity::should_yield_to_user(
                            authority.root(),
                        )
                    });
            // Only a held root or a waiting user action is ended by the
            // root's release. A model held by download custody (its paused
            // download, say) waits for that custody to end instead: waiting
            // for a root nothing holds would rerun this pass at once, and
            // again after every pass, for as long as the custody lasts.
            if waits_for_root || yields_to_user {
                tracing::info!(
                    "Reconcile(all): {} model(s) deferred until the library root is released",
                    reclassify
                        .deferred
                        .len()
                        .saturating_sub(custody_deferred_models)
                );
                schedule_after_root_release(primary.clone());
            }
            if !custody_held.is_empty() {
                tracing::info!(
                    "Reconcile(all): {} change(s) deferred until download custody of them ends",
                    custody_held.len()
                );
                schedule_after_custody_change(primary.clone(), custody_held);
            }

            if yields_to_user {
                tracing::info!(
                    "Reconcile(all): duplicate cleanup deferred while a user action waits for the library root"
                );
                let _ = primary.model_library.rebuild_index().await?;
                stage_partial_download_rows(primary, context).await?;
                return Ok(reclassify.changes);
            }
            let (post_cleanup, cleanup_custody_held) = context
                .run_blocking("reconcile duplicate cleanup after reclassification", {
                    let library = primary.model_library.clone();
                    move || {
                        let mut custody_held = Vec::new();
                        let report = library.cleanup_duplicate_repo_entries_noting(
                            cleanup_defers_custody.then_some(&mut custody_held),
                        )?;
                        Ok::<_, PumasError>((report, custody_held))
                    }
                })
                .await
                .map_err(|err| {
                    PumasError::Other(format!(
                        "Failed to join duplicate repo cleanup task: {}",
                        err
                    ))
                })??;
            schedule_after_custody_change(primary.clone(), cleanup_custody_held);
            if post_cleanup.duplicate_repo_groups > 0 {
                tracing::info!(
                    "Reconcile(all): post-reclassify duplicate cleanup groups={}, removed={}, unresolved_groups={}, normalized_ids={}",
                    post_cleanup.duplicate_repo_groups,
                    post_cleanup.removed_duplicate_dirs,
                    post_cleanup.unresolved_duplicate_groups,
                    post_cleanup.normalized_metadata_ids
                );
            }

            let _ = primary.model_library.rebuild_index().await?;
            // It needs to know what is there now. While the library is in use,
            // a later scan does it.
            let unfinished = context
                .run_blocking("release the claims of changes that are over", {
                    let library = primary.model_library.clone();
                    move || library.settle_unfinished_changes()
                })
                .await;
            for change in unfinished.ok().and_then(Result::ok).unwrap_or_default() {
                tracing::warn!(model_id = %change.model_id, "{}", change.reason);
            }
            stage_partial_download_rows(primary, context).await?;
            start_index_upkeep(&primary.runtime_tasks, &primary.model_library);
            Ok(reclassify.changes)
        }
        ReconcileScope::Model(model_id) => {
            let defers_custody = intent == ReconcileIntent::Opportunistic;
            match reconcile_model_scope(primary, context, model_id, defers_custody).await {
                // An owned move or deletion can take the model away after the
                // scope's existence check. The scope is then stale, exactly as
                // if the directory had been gone before it started.
                Err(PumasError::ModelNotFound { .. })
                    if !path_exists(&primary.model_library.library_root().join(model_id))
                        .await? =>
                {
                    tracing::debug!("Reconcile(model): {model_id} moved during reconciliation");
                    primary
                        .model_library
                        .settle_unfound_model_id(model_id)
                        .await?;
                    Ok(Vec::new())
                }
                result => result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn desired_retry_wakes_coalesce_and_stop_after_three_attempts() {
        let mut retry = DesiredRetryState::default();
        for expected in DESIRED_RETRY_DELAYS {
            let (delay, identity) = retry.schedule(true).unwrap();
            assert_eq!(delay, expected);
            assert!(
                retry.schedule(true).is_none(),
                "duplicate event cannot create a second wake"
            );
            assert!(retry.consume(&identity));
            assert!(
                !retry.consume(&identity),
                "one wake cannot be consumed twice"
            );
        }
        assert!(
            retry.schedule(true).is_none(),
            "automatic retries are bounded"
        );
        assert!(retry.schedule(false).is_none());
        assert_eq!(retry.schedule(true).unwrap().0, DESIRED_RETRY_DELAYS[0]);
    }

    #[test]
    fn settled_desired_episode_invalidates_its_old_wake() {
        let mut retry = DesiredRetryState::default();
        let (_, old) = retry.schedule(true).unwrap();
        retry.schedule(false);
        let (_, current) = retry.schedule(true).unwrap();
        assert!(!retry.consume(&old));
        assert!(retry.consume(&current));
    }

    #[tokio::test]
    async fn successful_run_delivers_dirty_event_that_arrived_during_its_snapshot() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let coordinator = &api.primary().reconciliation;
        let StartOutcome::Started(run) = coordinator
            .try_start(&ReconcileScope::AllModels, ReconcileIntent::Forced)
            .await
        else {
            panic!("fixture must admit initial run")
        };
        // A new ensure/watcher event arrives after the run selected its inputs.
        coordinator.mark_dirty_all().await;
        assert!(matches!(
            coordinator
                .try_start(&ReconcileScope::AllModels, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::InFlight
        ));
        run.finish_success(chrono::Utc::now().to_rfc3339()).await;
        schedule_dirty_followup(ReconciliationInputs::from(api.primary().as_ref()));
        // This exercises real filesystem/database work, not a latency contract.
        // Leave a bounded budget for parallel-suite contention without busy-polling.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let settled = {
                    let state = coordinator.lock_state();
                    !state.all.dirty && state.all.active_run.is_none()
                };
                if settled {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("coalesced event must run without another external trigger");
    }

    #[tokio::test]
    async fn cancelled_rebuild_retains_exclusion_until_blocking_cleanup_finishes() {
        let temp = TempDir::new().unwrap();
        let api = Arc::new(super::super::hf::tests::recovery_api_fixture(temp.path(), None).await);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = StdMutex::new(Some(entered_tx));
        let finished_tx = StdMutex::new(Some(finished_tx));
        let release_rx = StdMutex::new(release_rx);
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new(move |phase| {
            if matches!(phase, CleanupPhase::Finished) {
                let _ = finished_tx.lock().unwrap().take().unwrap().send(());
            } else {
                let _ = entered_tx.lock().unwrap().take().unwrap().send(());
                // Sender drop also releases the fixture on assertion failure.
                let _ = release_rx.lock().unwrap().recv();
            }
        }));

        let requesting = tokio::spawn({
            let api = api.clone();
            async move { api.rebuild_model_index().await }
        });
        entered_rx.await.unwrap();
        requesting.abort();
        assert!(requesting.await.unwrap_err().is_cancelled());
        let competing = api.rebuild_model_index().await;
        drop(release_tx);
        finished_rx.await.unwrap();
        assert!(matches!(
            competing,
            Err(PumasError::ModelIndexRefreshInProgress)
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match api.rebuild_model_index().await {
                    Err(PumasError::ModelIndexRefreshInProgress) => tokio::task::yield_now().await,
                    outcome => break outcome,
                }
            }
        })
        .await
        .expect("the owned reconciliation must settle after cleanup is released")
        .expect("a later rebuild must make progress after the cancelled request's run settles");
    }

    #[tokio::test]
    async fn busy_download_root_defers_background_reconciliation_without_failing_shutdown() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let root = crate::model_library::DownloadDestinationRoot::open(
            api.primary().model_library.library_root(),
        )
        .unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        trigger_reconciliation(
            api.primary().clone(),
            ReconcileScope::AllModels,
            "test-busy-download",
        )
        .await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
        let state = api.primary().reconciliation.lock_state();
        assert!(state.all.dirty, "deferred work must remain dirty");
        assert!(state.all.active_run.is_none());
        assert_eq!(
            state.desired_retry.attempts, 1,
            "busy custody requests a bounded retry"
        );
        drop(state);
        drop(grant);
    }

    #[tokio::test]
    async fn one_pass_waits_for_the_roots_release_however_often_work_defers() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let root = crate::model_library::DownloadDestinationRoot::open(
            api.primary().model_library.library_root(),
        )
        .unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        let inputs = ReconciliationInputs::from(api.primary().as_ref());
        let pending = || {
            api.primary()
                .reconciliation
                .after_release_pending
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        schedule_after_root_release(inputs.clone());
        assert!(pending());
        schedule_after_root_release(inputs.clone());
        assert!(pending(), "the second deferral joins the waiting pass");
        assert_eq!(
            api.primary()
                .reconciliation
                .lock_state()
                .desired_retry
                .attempts,
            1,
            "the bounded retry stays armed for a holder elsewhere"
        );

        drop(grant);
        tokio::time::timeout(Duration::from_secs(10), async {
            while pending() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the waiting pass runs once the root is released");

        // The follow-up pass that release started may hold the root briefly.
        let grant = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match root.try_acquire_execution_grant() {
                    Ok(grant) => return grant,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .unwrap();
        schedule_after_root_release(inputs);
        assert!(pending(), "a later deferral waits again");
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
        assert!(!pending(), "shutdown ends the waiting pass");
        drop(grant);
    }

    /// A model whose recorded subtype its files contradict, so a library pass
    /// plans a metadata write for it.
    async fn stale_model_fixture(api: &crate::PumasApi, model_id: &str) -> std::path::PathBuf {
        let dir = api.primary().model_library.library_root().join(model_id);
        std::fs::create_dir_all(&dir).unwrap();
        let header = br#"{"weight":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
        let bytes = [
            (header.len() as u64).to_le_bytes().as_slice(),
            header.as_slice(),
            1.0_f32.to_le_bytes().as_slice(),
        ]
        .concat();
        std::fs::write(dir.join("weights.safetensors"), bytes).unwrap();
        let metadata = crate::models::ModelMetadata {
            schema_version: Some(1),
            model_id: Some(model_id.into()),
            model_type: Some(model_id.split('/').next().unwrap().into()),
            family: Some("fixture".into()),
            official_name: Some("held".into()),
            cleaned_name: Some("held".into()),
            subtype: Some("stale-subtype".into()),
            ..Default::default()
        };
        api.primary()
            .model_library
            .save_metadata(&dir, &metadata)
            .await
            .unwrap();
        dir
    }

    #[tokio::test]
    async fn a_relocation_its_download_holds_waits_for_that_custody() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        // The recorded family differs from the folder's, so the pass moves
        // the model to llm/moved/held.
        let mut metadata = primary.model_library.load_metadata(&dir).unwrap().unwrap();
        metadata.family = Some("moved".into());
        primary
            .model_library
            .save_metadata(&dir, &metadata)
            .await
            .unwrap();
        let moved = primary.model_library.library_root().join("llm/moved/held");
        let authority = primary.model_library.mutation_authority().unwrap();
        let transfer = authority.begin_transfer_into(model_id, &dir);

        let scan = primary
            .model_library
            .reclassify_all_models_for_scan(true)
            .await
            .unwrap();
        assert_eq!(scan.result.deferred.len(), 1, "{:?}", scan.result.deferred);
        assert!(!scan.waits_for_root, "a free root is not waited for");
        // The relocation's refusal records its source and its target.
        assert_eq!(scan.custody_held.len(), 1);
        let held = &scan.custody_held[0];
        assert!(
            held.contains(&(model_id.to_string(), dir.clone())),
            "{held:?}"
        );
        assert!(held.iter().any(|(_, path)| path == &moved), "{held:?}");

        let passes = library_passes_started(primary);
        primary.reconciliation.mark_dirty_all().await;
        assert!(reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::AllModels,
            "test-relocation"
        )
        .await
        .unwrap());
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes + 1,
            "only the requested library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        assert!(dir.exists() && !moved.exists(), "the held model stays put");

        // The recheck of both targets finds the custody ended.
        authority.end_transfer(transfer);
        tokio::time::timeout(Duration::from_secs(30), async {
            while !moved.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the model is moved once its download's custody ends");
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_model_its_download_holds_does_not_rerun_the_library_pass() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        let authority = primary.model_library.mutation_authority().unwrap();
        // A paused or running download into the model's own folder.
        let transfer = authority.begin_transfer_into(model_id, &dir);

        let scan = primary
            .model_library
            .reclassify_all_models_for_scan(true)
            .await
            .unwrap();
        assert_eq!(scan.result.deferred.len(), 1, "{:?}", scan.result.deferred);
        assert!(
            scan.result.deferred[0]
                .1
                .starts_with("Download custody holds the model"),
            "{:?}",
            scan.result.deferred
        );
        assert!(
            !scan.waits_for_root,
            "the library root's release does not end the download's custody"
        );
        assert_eq!(
            scan.custody_held,
            vec![vec![(model_id.to_string(), dir.clone())]]
        );

        let passes = library_passes_started(primary);
        primary.reconciliation.mark_dirty_all().await;
        assert!(
            reconcile_on_demand(primary.as_ref(), ReconcileScope::AllModels, "test-held")
                .await
                .unwrap()
        );
        // The pass is settled: it waits for the custody to end, not for a
        // root no one holds, and no follow-up pass is owed or running,
        // however long the scheduler runs. Before the fix the waiting pass
        // found the root free at once, marked the library dirty and started
        // the next full pass, forever.
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes + 1,
            "only the requested library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        let record = primary.model_library.load_metadata(&dir).unwrap().unwrap();
        assert_eq!(record.subtype.as_deref(), Some("stale-subtype"));

        // The download ends: the model is reclassified without any other
        // event marking the library dirty.
        authority.end_transfer(transfer);
        wait_until_reclassified(primary, &dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    /// Waits (bounded) until the custody wait has checked custody at least
    /// once, then lets anything that check would start get scheduled.
    async fn settle_scheduler(primary: &PrimaryState) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while primary
                .reconciliation
                .custody_checks
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the custody wait checks custody");
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
    }

    fn assert_settled_waiting_for_custody(primary: &PrimaryState) {
        let coordinator = &primary.reconciliation;
        assert!(
            !coordinator
                .after_release_pending
                .load(std::sync::atomic::Ordering::SeqCst),
            "the root's release does not end the download's custody"
        );
        assert!(
            coordinator
                .after_custody_pending
                .load(std::sync::atomic::Ordering::SeqCst),
            "the deferral waits for the custody to end"
        );
        let state = coordinator.lock_state();
        assert!(!state.all.dirty, "no library pass is owed");
        assert!(state.all.active_run.is_none(), "no library pass runs");
        assert!(state
            .models
            .values()
            .all(|model| !model.dirty && model.active_run.is_none()));
    }

    /// Bounded: the custody wait wakes on the store change and its pass is
    /// short, so this only allows for a slow test host.
    async fn wait_until_reclassified(primary: &PrimaryState, dir: &std::path::Path) {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let subtype = primary
                    .model_library
                    .load_metadata(dir)
                    .unwrap()
                    .and_then(|metadata| metadata.subtype);
                if subtype.as_deref() != Some("stale-subtype") {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the model is reclassified once its download's custody ends");
    }

    async fn custody_checks_reach(primary: &PrimaryState, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while primary
                .reconciliation
                .custody_checks
                .load(std::sync::atomic::Ordering::SeqCst)
                < count
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the custody wait checks again");
    }

    #[tokio::test]
    async fn a_deferral_joining_the_custody_wait_is_checked_even_if_its_custody_already_ended() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let inputs = || ReconciliationInputs::from(primary.as_ref());
        let authority = primary.model_library.mutation_authority().unwrap();
        let (paused, joining) = ("llm/fixture/paused", "llm/fixture/joining");
        let paused_dir = stale_model_fixture(&api, paused).await;
        let joining_dir = stale_model_fixture(&api, joining).await;
        authority.begin_transfer_into(paused, &paused_dir);
        let joining_transfer = authority.begin_transfer_into(joining, &joining_dir);

        // The wait holds for a paused download.
        schedule_after_custody_change(inputs(), vec![vec![(paused.into(), paused_dir.clone())]]);
        custody_checks_reach(primary, 1).await;
        // Another model's custody ends while its pass is still running, so
        // the wait's recheck on that change does not know of it yet.
        authority.end_transfer(joining_transfer);
        custody_checks_reach(primary, 2).await;
        // When that pass defers the model, the wait checks it at once,
        // well before its backed-off recheck, and the model is reclassified.
        schedule_after_custody_change(inputs(), vec![vec![(joining.into(), joining_dir.clone())]]);
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_until_reclassified(primary, &joining_dir),
        )
        .await
        .expect("a joining deferral is checked when it joins");
        let record = primary
            .model_library
            .load_metadata(&paused_dir)
            .unwrap()
            .unwrap();
        assert_eq!(record.subtype.as_deref(), Some("stale-subtype"));
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn the_custody_wait_rechecks_custody_another_process_ends() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        let authority = primary.model_library.mutation_authority().unwrap();
        let transfer = authority.begin_transfer_into(model_id, &dir);
        *primary.reconciliation.custody_recheck_delay.lock().unwrap() =
            Some(Duration::from_millis(50));

        schedule_after_custody_change(
            ReconciliationInputs::from(primary.as_ref()),
            vec![vec![(model_id.into(), dir.clone())]],
        );
        // With nothing published, the timer rechecks; nothing starts while
        // custody holds.
        custody_checks_reach(primary, 3).await;
        assert_settled_waiting_for_custody(primary);
        let record = primary.model_library.load_metadata(&dir).unwrap().unwrap();
        assert_eq!(record.subtype.as_deref(), Some("stale-subtype"));

        // Custody ended by a writer that sends this process no signal is
        // found by a recheck.
        authority.end_transfer_elsewhere(transfer);
        wait_until_reclassified(primary, &dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_duplicate_group_its_download_holds_does_not_rerun_the_library_pass() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let (kept, stub, transfer) = held_duplicate_fixture(primary).await;
        let authority = primary.model_library.mutation_authority().unwrap();

        let passes = library_passes_started(primary);
        primary.reconciliation.mark_dirty_all().await;
        assert!(
            reconcile_on_demand(primary.as_ref(), ReconcileScope::AllModels, "test-dup")
                .await
                .unwrap()
        );
        // Before, the cleanup's refusal failed the pass, which waited for a
        // root no one holds and ran again at once, forever.
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes + 1,
            "only the requested library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        assert!(stub.exists(), "the held copy is left alone");

        authority.end_transfer(transfer);
        tokio::time::timeout(Duration::from_secs(30), async {
            while stub.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the duplicate is cleaned up once its download's custody ends");
        assert!(kept.exists());
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_requested_rebuild_reports_a_duplicate_group_its_download_holds() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let (_, stub, _) = held_duplicate_fixture(api.primary()).await;

        // As before: only a background pass leaves the group for the
        // custody wait; a rebuild the caller asked for says it is busy.
        assert!(matches!(
            api.rebuild_model_index().await,
            Err(PumasError::DownloadRootBusy)
        ));
        assert!(stub.exists());
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    /// Two copies of one repo, the metadata-only one under a paused
    /// download: the kept copy, the held copy and the transfer.
    async fn held_duplicate_fixture(primary: &PrimaryState) -> (PathBuf, PathBuf, uuid::Uuid) {
        let library = &primary.model_library;
        let copy = |model_id: &str| {
            let dir = library.library_root().join(model_id);
            std::fs::create_dir_all(&dir).unwrap();
            let metadata = crate::models::ModelMetadata {
                schema_version: Some(1),
                model_id: Some(model_id.into()),
                model_type: Some(model_id.split('/').next().unwrap().into()),
                family: Some("dup-test".into()),
                cleaned_name: Some("repo-cleanup".into()),
                repo_id: Some("example/repo-cleanup".into()),
                ..Default::default()
            };
            (dir, metadata)
        };
        let (kept, kept_metadata) = copy("llm/dup-test/repo-cleanup");
        let (stub, stub_metadata) = copy("unknown/dup-test/repo-cleanup");
        let header = br#"{"weight":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
        let bytes = [
            (header.len() as u64).to_le_bytes().as_slice(),
            header.as_slice(),
            1.0_f32.to_le_bytes().as_slice(),
        ]
        .concat();
        std::fs::write(kept.join("model.safetensors"), bytes).unwrap();
        library.save_metadata(&kept, &kept_metadata).await.unwrap();
        library.save_metadata(&stub, &stub_metadata).await.unwrap();
        let authority = library.mutation_authority().unwrap();
        // A paused download into the metadata-only copy.
        let transfer = authority.begin_transfer_into("unknown/dup-test/repo-cleanup", &stub);
        (kept, stub, transfer)
    }

    #[tokio::test]
    async fn the_custody_wait_follow_up_outlasts_a_forced_run_that_fails() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        *primary.reconciliation.custody_recheck_delay.lock().unwrap() =
            Some(Duration::from_millis(50));
        // A forced run (a lookup) is in flight when custody ends.
        let StartOutcome::Started(forced) = primary
            .reconciliation
            .try_start(&ReconcileScope::AllModels, ReconcileIntent::Forced)
            .await
        else {
            panic!("the forced run starts");
        };

        // Custody already ended: the wait's first check finds it so and
        // tries to start the follow-up, which the forced run turns away.
        schedule_after_custody_change(
            ReconciliationInputs::from(primary.as_ref()),
            vec![vec![(model_id.into(), dir.clone())]],
        );
        custody_checks_reach(primary, 1).await;
        // The forced run fails, which starts no follow-up of its own.
        forced.finish_failure().await;
        wait_until_reclassified(primary, &dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    fn library_passes_started(primary: &PrimaryState) -> usize {
        primary
            .reconciliation
            .library_passes_started
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A folder of model files with no metadata, which a pass adopts.
    fn orphan_fixture(primary: &PrimaryState, model_id: &str) -> PathBuf {
        let dir = primary.model_library.library_root().join(model_id);
        std::fs::create_dir_all(&dir).unwrap();
        let header = br#"{"weight":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
        let bytes = [
            (header.len() as u64).to_le_bytes().as_slice(),
            header.as_slice(),
            1.0_f32.to_le_bytes().as_slice(),
        ]
        .concat();
        std::fs::write(dir.join("model.safetensors"), bytes).unwrap();
        dir
    }

    async fn wait_until_adopted(dir: &Path) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !dir.join("metadata.json").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the orphan is adopted once its download's custody ends");
    }

    #[tokio::test]
    async fn an_orphan_its_download_holds_does_not_rerun_the_library_pass() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/orphan";
        let dir = orphan_fixture(primary, model_id);
        let authority = primary.model_library.mutation_authority().unwrap();
        let transfer = authority.begin_transfer_into(model_id, &dir);

        let passes = library_passes_started(primary);
        primary.reconciliation.mark_dirty_all().await;
        assert!(
            reconcile_on_demand(primary.as_ref(), ReconcileScope::AllModels, "test-orphan")
                .await
                .unwrap()
        );
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes + 1,
            "only the requested library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        assert!(!dir.join("metadata.json").exists());

        authority.end_transfer(transfer);
        wait_until_adopted(&dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_model_scope_pass_on_an_orphan_its_download_holds_starts_no_library_pass() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/orphan";
        let dir = orphan_fixture(primary, model_id);
        let authority = primary.model_library.mutation_authority().unwrap();
        let transfer = authority.begin_transfer_into(model_id, &dir);

        primary.reconciliation.mark_dirty_model(model_id).await;
        let passes = library_passes_started(primary);
        assert!(reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::Model(model_id.into()),
            "test-orphan-model"
        )
        .await
        .unwrap());
        // Before, the adoption's refusal took the busy branch, whose wait
        // found the root free and started a full library pass at once.
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes,
            "no library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        assert!(!dir.join("metadata.json").exists());

        authority.end_transfer(transfer);
        wait_until_adopted(&dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_model_deferred_by_the_held_root_waits_for_its_release() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        stale_model_fixture(&api, "llm/fixture/held").await;
        let authority = api.primary().model_library.mutation_authority().unwrap();
        let grant = authority.root().try_acquire_execution_grant().unwrap();

        let scan = api
            .primary()
            .model_library
            .reclassify_all_models_for_scan(true)
            .await
            .unwrap();
        assert_eq!(scan.result.deferred.len(), 1, "{:?}", scan.result.deferred);
        assert!(scan.waits_for_root, "{:?}", scan.result.deferred);
        drop(grant);
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_held_root_is_waited_for_even_while_custody_holds_the_model() {
        // A held root refuses before custody is consulted, so a model that
        // custody also holds waits for the root's release, which can end
        // both: a download finalizer drops its quarantine before it
        // releases the root. A pass after the release meets the custody, if
        // it still holds, and waits for that.
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        let authority = api.primary().model_library.mutation_authority().unwrap();
        authority.begin_transfer_into(model_id, &dir);
        let grant = authority.root().try_acquire_execution_grant().unwrap();

        let scan = api
            .primary()
            .model_library
            .reclassify_all_models_for_scan(true)
            .await
            .unwrap();
        assert_eq!(scan.result.deferred.len(), 1, "{:?}", scan.result.deferred);
        assert!(scan.waits_for_root, "{:?}", scan.result.deferred);
        assert!(scan.custody_held.is_empty(), "{:?}", scan.custody_held);
        drop(grant);
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_model_scope_pass_on_a_model_its_download_holds_starts_no_library_pass() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        let authority = primary.model_library.mutation_authority().unwrap();
        let transfer = authority.begin_transfer_into(model_id, &dir);

        primary.reconciliation.mark_dirty_model(model_id).await;
        let passes = library_passes_started(primary);
        assert!(reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::Model(model_id.into()),
            "test-held-model"
        )
        .await
        .unwrap());
        settle_scheduler(primary).await;
        assert_eq!(
            library_passes_started(primary),
            passes,
            "no library pass ran"
        );
        assert_settled_waiting_for_custody(primary);
        let record = primary.model_library.load_metadata(&dir).unwrap().unwrap();
        assert_eq!(record.subtype.as_deref(), Some("stale-subtype"));

        authority.end_transfer(transfer);
        wait_until_reclassified(primary, &dir).await;
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_lookup_of_a_model_its_download_holds_reports_it_busy() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let model_id = "llm/fixture/held";
        let dir = stale_model_fixture(&api, model_id).await;
        primary
            .model_library
            .mutation_authority()
            .unwrap()
            .begin_transfer_into(model_id, &dir);

        // A caller that asked for the model is told custody holds it, as
        // before; only a background pass defers it quietly.
        assert!(matches!(
            reconcile_model_lookup(primary.as_ref(), model_id).await,
            Err(PumasError::DownloadRootBusy)
        ));
        assert!(!primary
            .reconciliation
            .after_custody_pending
            .load(std::sync::atomic::Ordering::SeqCst));
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn a_background_full_scan_does_not_start_while_a_user_action_waits_for_the_root() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new({
            let entered = entered.clone();
            move |phase| {
                if matches!(phase, CleanupPhase::Entered) {
                    entered.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }));
        let authority = api.primary().model_library.mutation_authority().unwrap();
        let waiting = crate::model_library::library_activity::user_action_waiting(authority.root());

        reconcile_on_demand(
            api.primary().as_ref(),
            ReconcileScope::AllModels,
            "test-user-waiting",
        )
        .await
        .unwrap();
        assert!(
            !entered.load(std::sync::atomic::Ordering::SeqCst),
            "the scan gives way before its cleanup"
        );
        {
            let state = api.primary().reconciliation.lock_state();
            assert!(state.all.dirty, "the yielded scan stays owed");
            assert!(state.all.active_run.is_none());
        }
        drop(waiting);
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn busy_download_root_remains_a_forced_refresh_error_without_failing_shutdown() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let root = crate::model_library::DownloadDestinationRoot::open(
            api.primary().model_library.library_root(),
        )
        .unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        assert!(matches!(
            api.rebuild_model_index().await,
            Err(PumasError::DownloadRootBusy)
        ));
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
        assert!(api.primary().reconciliation.lock_state().all.dirty);
        drop(grant);
    }

    #[tokio::test]
    async fn runtime_shutdown_retains_reconciliation_exclusion_until_cleanup_settles() {
        let temp = TempDir::new().unwrap();
        let api = Arc::new(super::super::hf::tests::recovery_api_fixture(temp.path(), None).await);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = StdMutex::new(Some(entered_tx));
        let release_rx = StdMutex::new(release_rx);
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new(move |phase| {
            if matches!(phase, CleanupPhase::Entered) {
                let _ = entered_tx.lock().unwrap().take().unwrap().send(());
                let _ = release_rx.lock().unwrap().recv();
            }
        }));
        let requester = tokio::spawn({
            let api = api.clone();
            async move { api.rebuild_model_index().await }
        });
        entered_rx.await.unwrap();
        let owner = api.primary().runtime_tasks.clone();
        owner.close();
        let shutdown = tokio::spawn(async move { owner.shutdown_owned().await });
        requester.abort();
        assert!(requester.await.unwrap_err().is_cancelled());
        assert!(matches!(
            api.primary()
                .reconciliation
                .try_start(&ReconcileScope::AllModels, ReconcileIntent::Forced)
                .await,
            StartOutcome::InFlight
        ));
        assert!(
            !shutdown.is_finished(),
            "shutdown must retain the held cleanup effect"
        );
        drop(release_tx);
        tokio::time::timeout(Duration::from_secs(5), shutdown)
            .await
            .expect("shutdown must settle after cleanup")
            .unwrap()
            .unwrap();
        assert!(api
            .primary()
            .reconciliation
            .lock_state()
            .all
            .active_run
            .is_none());
    }

    /// An instance with its own registry, to see whether its entry goes.
    async fn registered_instance() -> (TempDir, crate::PumasApi, crate::registry::LibraryRegistry) {
        let temp = TempDir::new().unwrap();
        let registry =
            crate::registry::LibraryRegistry::open_at(&temp.path().join("registry.db")).unwrap();
        let api = open_registered_instance(&temp, &registry).await;
        (temp, api, registry)
    }

    async fn open_registered_instance(
        temp: &TempDir,
        registry: &crate::registry::LibraryRegistry,
    ) -> crate::PumasApi {
        let api = crate::PumasApi::builder(temp.path().join("root"))
            .auto_create_dirs(true)
            .with_registry(registry.clone())
            .with_hf_client(false)
            .with_process_manager(false)
            .with_connectivity_probe(false)
            // Only the scans that a test starts.
            .with_model_library_watcher(false)
            .build()
            .await
            .unwrap();
        assert_eq!(registry.list_instances().unwrap().len(), 1);
        api
    }

    async fn start_scan(api: &crate::PumasApi, scope: ReconcileScope) -> ReconciliationReceiver {
        let primary = api.primary();
        let StartOutcome::Started(run) = primary
            .reconciliation
            .try_start(&scope, ReconcileIntent::Forced)
            .await
        else {
            panic!("no other scan runs");
        };
        start_owned_reconciliation(primary, scope, "test", run)
    }

    #[tokio::test]
    async fn closing_during_a_scan_releases_the_instance() {
        let (_temp, api, registry) = registered_instance().await;
        let model_id = "llm/test/new";
        let folder = api.primary().model_library.library_root().join(model_id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("new.gguf"), b"GGUF").unwrap();
        // Nothing here yields to the scan, so it runs only after the close and
        // is refused the work that adopts the model.
        let scan = start_scan(&api, ReconcileScope::Model(model_id.into())).await;
        api.primary().runtime_tasks.close();
        let error = scan.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("runtime task owner is closed"), "{error}");
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_scan_that_failed_earlier_does_not_block_closing() {
        let (_temp, api, registry) = registered_instance().await;
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new(|_| panic!("synthetic scan failure")));
        assert!(start_scan(&api, ReconcileScope::AllModels)
            .await
            .await
            .unwrap()
            .is_err());
        // A file where a model's folder belongs.
        #[cfg(unix)]
        {
            let family = api.primary().model_library.library_root().join("llm/test");
            std::fs::create_dir_all(&family).unwrap();
            std::fs::write(family.join("stray.gguf"), b"GGUF").unwrap();
            let scan = start_scan(&api, ReconcileScope::Model("llm/test/stray.gguf".into()));
            assert!(scan.await.await.unwrap().is_err());
        }
        // A model that is still being copied into the library: its header is
        // cut off.
        let copied = api
            .primary()
            .model_library
            .library_root()
            .join("llm/test/copied");
        std::fs::create_dir_all(&copied).unwrap();
        let mut cut_off = 4096_u64.to_le_bytes().to_vec();
        cut_off.extend(br#"{"model.embed_tokens.weight":"#);
        std::fs::write(copied.join("model.safetensors"), cut_off).unwrap();
        let scan = start_scan(&api, ReconcileScope::Model("llm/test/copied".into()));
        assert!(scan.await.await.unwrap().is_err());
        assert!(!copied.join("metadata.json").exists());
        // Folders that Pumas cannot write to: a new model, and a known one
        // whose record a scan would update.
        #[cfg(unix)]
        for known in [false, true] {
            use std::os::unix::fs::PermissionsExt;
            let id = format!("llm/test/read-only-{known}");
            let folder = api.primary().model_library.library_root().join(&id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("model.onnx"), b"data").unwrap();
            let record = folder.join("metadata.json");
            if known {
                let metadata = ModelMetadata {
                    model_id: Some(id.clone()),
                    model_type: Some("llm".into()),
                    family: Some("test".into()),
                    ..Default::default()
                };
                std::fs::write(&record, serde_json::to_vec(&metadata).unwrap()).unwrap();
            }
            let before = std::fs::read(&record).ok();
            let access = |mode| {
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            access(0o555);
            // Permissions do not stop root.
            let probe = folder.join("probe");
            if std::fs::write(&probe, b"").is_ok() {
                access(0o755);
                std::fs::remove_dir_all(&folder).unwrap();
                continue;
            }
            let scan = start_scan(&api, ReconcileScope::Model(id)).await.await;
            access(0o755);
            let error = scan.unwrap().unwrap_err().to_string();
            assert!(error.contains("metadata.json"), "{error}");
            assert_eq!(std::fs::read(&record).ok(), before);
        }
        let _ = start_scan(&api, ReconcileScope::AllModels).await.await;
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_panic_while_a_scan_reads_a_new_model_does_not_block_closing() {
        let (_temp, api, registry) = registered_instance().await;
        let library = api.primary().model_library.clone();
        let steps = Arc::new(StdMutex::new(Vec::new()));
        // Each scan panics one step later than the one before, until one of
        // them registers the model.
        let mut scans = 0..20;
        loop {
            let scan = scans.next().expect("a scan without a panic registers it");
            let folder = library.library_root().join("llm/test/new");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("model.onnx"), b"data").unwrap();
            let seen = steps.clone();
            seen.lock().unwrap().clear();
            *library.import_read_hook.lock().unwrap() = Some(Arc::new(move |step| {
                let mut seen = seen.lock().unwrap();
                seen.push(step);
                if seen.len() == scan + 1 {
                    drop(seen);
                    panic!("synthetic panic while reading");
                }
            }));
            let scope = ReconcileScope::Model("llm/test/new".into());
            let done = start_scan(&api, scope).await.await.unwrap();
            assert_eq!(done.is_ok(), folder.join("metadata.json").exists());
            if done.is_ok() {
                // Every step before the first change is one that only reads.
                assert_eq!(
                    steps.lock().unwrap().as_slice(),
                    [
                        "observe in-place publication readiness",
                        "read model to import",
                        "read model to import",
                        "read model to import",
                        "resolve imported model type",
                        "read model to import",
                        "read model to import",
                        "record stored companion files",
                    ]
                );
                break;
            }
        }
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    /// A model whose record names another family than its folder: a scan moves
    /// it to `audio/openai/whisper`.
    fn add_misplaced_model(api: &crate::PumasApi) -> (std::path::PathBuf, std::path::PathBuf) {
        let bucket = api.primary().model_library.library_root().join("audio");
        let folder = bucket.join("old/whisper");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("model.safetensors"), b"data").unwrap();
        std::fs::write(
            folder.join("config.json"),
            r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#,
        )
        .unwrap();
        let metadata = ModelMetadata {
            model_id: Some("audio/old/whisper".into()),
            model_type: Some("audio".into()),
            family: Some("openai".into()),
            ..Default::default()
        };
        std::fs::write(
            folder.join("metadata.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        (folder, bucket.join("openai/whisper"))
    }

    #[cfg(unix)]
    fn set_access(folder: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    async fn scan_misplaced_model(api: &crate::PumasApi) -> Result<Vec<(String, String)>> {
        let scope = ReconcileScope::Model("audio/old/whisper".into());
        start_scan(api, scope).await.await.unwrap()
    }

    /// A scan that cannot move the model, since the folder above is read-only.
    /// `None` where permissions do not apply, as for root.
    #[cfg(unix)]
    async fn failed_move(
        api: &crate::PumasApi,
    ) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        let (old, new) = add_misplaced_model(api);
        let bucket = old.ancestors().nth(2).unwrap().to_path_buf();
        set_access(&bucket, 0o555);
        let applies = std::fs::write(bucket.join("probe"), b"").is_err();
        let failed = scan_misplaced_model(api).await;
        set_access(&bucket, 0o755);
        if !applies {
            return None;
        }
        let error = failed.unwrap_err().to_string();
        assert!(error.contains("Permission denied"), "{error}");
        assert!(old.join("model.safetensors").exists() && !new.exists());
        Some((old, new))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_that_moved_nothing_does_not_block_closing() {
        let (_temp, api, registry) = registered_instance().await;
        if failed_move(&api).await.is_none() {
            return;
        }
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_that_moved_nothing_is_done_by_the_next_full_scan() {
        let (_temp, api, _registry) = registered_instance().await;
        // The files of a model that was at the new place are missing.
        let library = api.primary().model_library.clone();
        let index = library.index();
        let missing = "audio/openai/whisper";
        index
            .upsert(&crate::index::ModelRecord {
                id: missing.into(),
                path: library.library_root().join(missing).display().to_string(),
                cleaned_name: "whisper".into(),
                official_name: "the missing model".into(),
                model_type: "audio".into(),
                tags: Vec::new(),
                hashes: Default::default(),
                metadata: serde_json::json!({}),
                updated_at: String::new(),
            })
            .unwrap();
        library.settle_unfound_model_id(missing).await.unwrap();
        assert!(index.get(missing).unwrap().unwrap().files_missing());
        let Some((old, new)) = failed_move(&api).await else {
            return;
        };
        assert!(index.get(missing).unwrap().unwrap().files_missing());
        let scan = start_scan(&api, ReconcileScope::AllModels).await;
        scan.await.unwrap().unwrap();
        assert!(!old.exists() && new.join("model.safetensors").exists());
        assert!(index.get("audio/old/whisper").unwrap().is_none());
        assert!(!index.get(missing).unwrap().unwrap().files_missing());
        assert!(index
            .list_intent_model_deletion_claims()
            .unwrap()
            .is_empty());
    }

    /// v0.9.0 and v0.9.1 kept the claims of a move that failed, and no later
    /// version could move or delete the model.
    #[tokio::test]
    async fn a_model_that_v0_9_could_not_move_is_moved_after_an_update() {
        let (temp, api, registry) = registered_instance().await;
        let (old, new) = add_misplaced_model(&api);
        let library = api.primary().model_library.clone();
        library.index_model_dir(&old).await.unwrap();
        for model_id in ["audio/old/whisper", "audio/openai/whisper"] {
            library
                .index()
                .claim_intent_model_deletion(model_id, uuid::Uuid::new_v4())
                .unwrap();
        }
        // The other copy of the same repository must not end the scan early.
        let copy = library.library_root().join("audio/copy/whisper");
        std::fs::create_dir_all(&copy).unwrap();
        for folder in [&old, &copy] {
            std::fs::write(folder.join("model.safetensors"), folder.to_str().unwrap()).unwrap();
            let mut metadata = library.load_metadata(folder).unwrap().unwrap_or_default();
            metadata.repo_id = Some("openai/whisper".into());
            library.save_metadata(folder, &metadata).await.unwrap();
        }
        drop(library);
        api.shutdown_instance().await.unwrap();
        drop(api);

        let api = open_registered_instance(&temp, &registry).await;
        let scan = start_scan(&api, ReconcileScope::AllModels).await;
        scan.await.unwrap().unwrap();
        assert!(!old.exists() && new.join("model.safetensors").exists());
        let index = api.primary().model_library.index();
        assert!(index
            .list_intent_model_deletion_claims()
            .unwrap()
            .is_empty());
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    /// List the weights of [`add_misplaced_model`], as an import does.
    async fn list_weights(library: &crate::model_library::ModelLibrary, folder: &std::path::Path) {
        library
            .update_metadata(folder, |metadata| {
                metadata.files = Some(vec![crate::models::ModelFileInfo {
                    name: "model.safetensors".into(),
                    original_name: None,
                    size: Some(4),
                    sha256: None,
                    blake3: None,
                }]);
            })
            .await
            .unwrap();
    }

    /// The record still names the old place when the scan begins.
    #[tokio::test]
    async fn a_model_that_was_moved_by_hand_is_released_by_the_first_full_scan() {
        let (temp, api, registry) = registered_instance().await;
        let (old, new) = add_misplaced_model(&api);
        let library = api.primary().model_library.clone();
        list_weights(&library, &old).await;
        library.index_model_dir(&old).await.unwrap();
        library.index().give_person_records("audio/old/whisper");
        for model_id in ["audio/old/whisper", "audio/openai/whisper"] {
            library
                .index()
                .claim_intent_model_deletion(model_id, uuid::Uuid::new_v4())
                .unwrap();
        }
        drop(library);
        api.shutdown_instance().await.unwrap();
        drop(api);
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::rename(&old, &new).unwrap();

        let api = open_registered_instance(&temp, &registry).await;
        let scan = start_scan(&api, ReconcileScope::AllModels).await;
        scan.await.unwrap().unwrap();
        let library = api.primary().model_library.clone();
        let index = library.index();
        assert!(index
            .list_intent_model_deletion_claims()
            .unwrap()
            .is_empty());
        let metadata = library.load_metadata(&new).unwrap().unwrap();
        assert_eq!(metadata.model_id.as_deref(), Some("audio/openai/whisper"));
        assert!(new.join("model.safetensors").exists());
        // What a person recorded came along.
        assert!(index.holds_person_records("audio/openai/whisper").unwrap());
        drop(library);
        api.shutdown_instance().await.unwrap();
    }

    /// The move stopped before it came to the index, which still lists the
    /// model at its old place. The rebuild of the index in that scan notices.
    #[tokio::test]
    async fn a_full_scan_releases_claims_by_what_it_found() {
        let (_temp, api, _registry) = registered_instance().await;
        let (old, new) = add_misplaced_model(&api);
        let library = api.primary().model_library.clone();
        list_weights(&library, &old).await;
        library.index_model_dir(&old).await.unwrap();
        let index = library.index();
        let (old_id, new_id) = ("audio/old/whisper", "audio/openai/whisper");
        let before = index.get(old_id).unwrap().unwrap();
        // Nothing is left to change about the model itself.
        for _ in 0..2 {
            let scan = start_scan(&api, ReconcileScope::AllModels).await;
            scan.await.unwrap().unwrap();
        }
        assert!(!old.exists() && new.exists() && index.get(old_id).unwrap().is_none());
        index.upsert(&before).unwrap();
        for model_id in [old_id, new_id] {
            index
                .claim_intent_model_deletion(model_id, uuid::Uuid::new_v4())
                .unwrap();
        }
        let scan = start_scan(&api, ReconcileScope::AllModels).await;
        scan.await.unwrap().unwrap();
        assert!(index.get(old_id).unwrap().unwrap().files_missing());
        assert!(index
            .list_intent_model_deletion_claims()
            .unwrap()
            .is_empty());
        assert!(new.join("model.safetensors").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_that_could_not_be_prepared_does_not_block_closing() {
        let (temp, api, registry) = registered_instance().await;
        let (old, new) = add_misplaced_model(&api);
        // The folder that the model belongs in is a link to another place,
        // which Pumas does not follow.
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, new.parent().unwrap()).unwrap();
        assert!(scan_misplaced_model(&api).await.is_err());
        assert!(old.join("model.safetensors").exists());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        let index = api.primary().model_library.index();
        assert!(index
            .list_intent_model_deletion_claims()
            .unwrap()
            .is_empty());
        api.shutdown_instance().await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_that_failed_half_way_keeps_the_instance_registered() {
        let (_temp, api, registry) = registered_instance().await;
        let (old, new) = add_misplaced_model(&api);
        let library = api.primary().model_library.clone();
        // The model has moved. Now its folder refuses the new record, with the
        // same error as a folder that refuses the move.
        library.set_metadata_write_notifier(Some(Arc::new(|record: std::path::PathBuf| {
            set_access(record.parent().unwrap(), 0o555)
        })));
        let failed = scan_misplaced_model(&api).await;
        library.set_metadata_write_notifier(None);
        assert!(!old.exists() && new.exists());
        set_access(&new, 0o755);
        // Permissions do not stop root.
        let Err(error) = failed else { return };
        assert!(error.to_string().contains("metadata.json"), "{error}");
        assert_eq!(
            library
                .index()
                .list_intent_model_deletion_claims()
                .unwrap()
                .len(),
            2
        );
        assert!(api.shutdown_instance().await.is_err());
        assert_eq!(registry.list_instances().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_instance_stays_registered_while_a_scan_still_works() {
        let (_temp, api, registry) = registered_instance().await;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = StdMutex::new(Some(entered_tx));
        let release_rx = StdMutex::new(release_rx);
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new(move |phase| {
            if matches!(phase, CleanupPhase::Entered) {
                let _ = entered_tx.lock().unwrap().take().unwrap().send(());
                let _ = release_rx.lock().unwrap().recv();
            }
        }));
        drop(start_scan(&api, ReconcileScope::AllModels).await);
        entered_rx.await.unwrap();
        let mut closing = Box::pin(api.shutdown_instance());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut closing)
                .await
                .is_err()
        );
        assert_eq!(registry.list_instances().unwrap().len(), 1);
        drop(release_tx);
        closing.await.unwrap();
        assert!(registry.list_instances().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rebuild_propagates_blocking_cleanup_failure_and_allows_retry() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        *api.primary()
            .reconciliation
            .cleanup_observer
            .lock()
            .unwrap() = Some(Arc::new(|_| panic!("synthetic blocking cleanup failure")));

        let error = api.rebuild_model_index().await.unwrap_err();
        assert!(
            matches!(error, PumasError::Other(message) if message.contains("Failed to join duplicate repo cleanup task"))
        );
        api.rebuild_model_index().await.unwrap();
    }

    #[test]
    fn test_internal_library_artifact_path_filtering() {
        let root = Path::new("/library");

        assert!(is_internal_library_artifact_path(
            root,
            Path::new("/library")
        ));
        assert!(is_internal_library_artifact_path(
            root,
            Path::new("/library/models.db")
        ));
        assert!(is_internal_library_artifact_path(
            root,
            Path::new("/library/models.db-wal")
        ));
        assert!(is_internal_library_artifact_path(
            root,
            Path::new("/library/link_registry.json")
        ));
        assert!(is_internal_library_artifact_path(
            root,
            Path::new("/library/migration-reports/index.json")
        ));

        assert!(!is_internal_library_artifact_path(
            root,
            Path::new("/library/llm/llama/model-a/metadata.json")
        ));
        assert!(!is_internal_library_artifact_path(
            root,
            Path::new("/library/llm")
        ));
    }

    #[test]
    fn test_should_run_event_driven_only() {
        let mut scope = ScopeRuntimeState::default();
        assert!(should_run(&scope, Duration::from_secs(5)));

        scope.last_checked_instant = Some(Instant::now());
        assert!(!should_run(&scope, Duration::from_secs(5)));

        scope.dirty = true;
        assert!(should_run(&scope, Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn successful_scope_suppresses_rerun_until_dirty() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let scope = ReconcileScope::AllModels;

        let run = match coordinator
            .try_start(&scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh scope must start"),
        };
        run.finish_success("2026-03-11T00:00:00Z".to_string()).await;

        assert!(matches!(
            coordinator
                .try_start(&scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Clean
        ));

        coordinator.mark_dirty_all().await;
        assert!(matches!(
            coordinator
                .try_start(&scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn failed_scope_remains_dirty_and_retryable() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let scope = ReconcileScope::AllModels;

        let run = match coordinator
            .try_start(&scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh scope must start"),
        };
        run.finish_failure().await;

        assert!(matches!(
            coordinator
                .try_start(&scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn dirty_mark_during_in_flight_success_remains_retryable() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let scope = ReconcileScope::AllModels;

        let run = match coordinator.try_start(&scope, ReconcileIntent::Forced).await {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh scope must start"),
        };
        coordinator.mark_dirty_all().await;
        assert!(matches!(
            coordinator.try_start(&scope, ReconcileIntent::Forced).await,
            StartOutcome::InFlight
        ));
        run.finish_success("2026-09-03T00:00:00Z".to_string()).await;

        assert!(matches!(
            coordinator
                .try_start(&scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn full_scope_retries_model_dirtied_during_its_run() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let all_scope = ReconcileScope::AllModels;
        let model_scope = ReconcileScope::Model("llm/acme/model".to_string());

        let initial = match coordinator
            .try_start(&all_scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh full scope must start"),
        };
        initial
            .finish_success("2026-09-03T00:00:00Z".to_string())
            .await;

        let full_run = match coordinator
            .try_start(&all_scope, ReconcileIntent::Forced)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("forced full scope must start"),
        };
        coordinator.mark_dirty_model("llm/acme/model").await;
        assert!(matches!(
            coordinator
                .try_start(&model_scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::InFlight
        ));
        full_run
            .finish_success("2026-09-03T00:00:01Z".to_string())
            .await;

        assert!(matches!(
            coordinator
                .try_start(&all_scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn model_scope_observes_full_dirty_without_clearing_it() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let all_scope = ReconcileScope::AllModels;
        let model_scope = ReconcileScope::Model("llm/acme/model".to_string());

        let initial_model = match coordinator
            .try_start(&model_scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh model scope must start"),
        };
        initial_model
            .finish_success("2026-09-03T00:00:00Z".to_string())
            .await;
        coordinator.mark_dirty_all().await;

        let model_run = match coordinator
            .try_start(&model_scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            StartOutcome::Clean => panic!("full-scope dirtiness must be visible to model reads"),
            StartOutcome::InFlight => panic!("no reconciliation is in flight"),
        };
        model_run
            .finish_success("2026-09-03T00:00:01Z".to_string())
            .await;

        assert!(matches!(
            coordinator
                .try_start(&model_scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Clean
        ));
        assert!(matches!(
            coordinator
                .try_start(&all_scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
        assert!(matches!(
            coordinator
                .try_start(&model_scope, ReconcileIntent::Opportunistic)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn full_and_model_scopes_exclude_each_other_and_drop_releases_ownership() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let all_scope = ReconcileScope::AllModels;
        let model_scope = ReconcileScope::Model("llm/acme/model".to_string());

        let all_run = match coordinator
            .try_start(&all_scope, ReconcileIntent::Forced)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("full scope must start"),
        };
        assert!(matches!(
            coordinator
                .try_start(&model_scope, ReconcileIntent::Forced)
                .await,
            StartOutcome::InFlight
        ));
        drop(all_run);

        let model_run = match coordinator
            .try_start(&model_scope, ReconcileIntent::Forced)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("dropped full run must release ownership"),
        };
        assert!(matches!(
            coordinator
                .try_start(&all_scope, ReconcileIntent::Forced)
                .await,
            StartOutcome::InFlight
        ));
        drop(model_run);

        assert!(matches!(
            coordinator
                .try_start(&all_scope, ReconcileIntent::Forced)
                .await,
            StartOutcome::Started(_)
        ));
    }

    #[tokio::test]
    async fn stale_completion_cannot_finish_a_newer_run() {
        let coordinator = Arc::new(ReconciliationCoordinator::new(
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));
        let scope = ReconcileScope::AllModels;

        let stale_run = match coordinator.try_start(&scope, ReconcileIntent::Forced).await {
            StartOutcome::Started(run) => run,
            _ => panic!("first run must start"),
        };
        let stale_identity = stale_run.identity.clone();
        drop(stale_run);

        let current_run = match coordinator.try_start(&scope, ReconcileIntent::Forced).await {
            StartOutcome::Started(run) => run,
            _ => panic!("replacement run must start"),
        };
        coordinator.finish_success_if_current(
            &scope,
            &stale_identity,
            "2026-09-03T00:00:00Z".to_string(),
        );

        assert!(matches!(
            coordinator.try_start(&scope, ReconcileIntent::Forced).await,
            StartOutcome::InFlight
        ));
        current_run.finish_failure().await;
    }

    #[test]
    fn test_partial_download_dir_is_not_importable() {
        let temp = TempDir::new().unwrap();
        let model_dir = temp.path().join("llm").join("test").join("partial");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.gguf.part"), b"partial").unwrap();

        assert!(has_download_leftovers(&model_dir));
        assert!(!has_importable_model_files(&model_dir));
    }

    #[test]
    fn test_completed_model_file_is_importable() {
        let temp = TempDir::new().unwrap();
        let model_dir = temp.path().join("llm").join("test").join("complete");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.gguf"), b"ok").unwrap();

        assert!(!has_download_leftovers(&model_dir));
        assert!(has_importable_model_files(&model_dir));
    }

    #[test]
    fn test_non_fatal_adoption_error_classification() {
        assert!(is_non_fatal_adoption_error(
            "No model files found in directory"
        ));
        assert!(is_non_fatal_adoption_error(
            "Incomplete shard set 'model': have 1/2 shards"
        ));
        assert!(!is_non_fatal_adoption_error("permission denied"));
    }

    #[test]
    fn test_watcher_write_suppressor_expires_entries() {
        let suppressor = WatcherWriteSuppressor::new(Duration::from_millis(1));
        let path = PathBuf::from("/library/llm/llama/model-a/metadata.json");

        suppressor.record(path.clone());
        assert!(suppressor.should_ignore(&path));

        std::thread::sleep(Duration::from_millis(10));
        assert!(!suppressor.should_ignore(&path));
    }

    #[test]
    fn test_classify_watcher_changes_ignores_suppressed_metadata_and_model_dir_events() {
        let root = Path::new("/library");
        let suppressor = WatcherWriteSuppressor::new(WATCHER_WRITE_SUPPRESSION_TTL);
        let metadata_path = root
            .join("llm")
            .join("llama")
            .join("model-a")
            .join("metadata.json");
        let model_dir = root.join("llm").join("llama").join("model-a");
        let sibling_config = model_dir.join("config.json");
        let sibling_weights = model_dir.join("weights.gguf");
        let external_path = root
            .join("llm")
            .join("llama")
            .join("model-b")
            .join("weights.gguf");

        suppressor.record(metadata_path);
        let summary = classify_watcher_changes(
            root,
            &suppressor,
            vec![model_dir, sibling_config, sibling_weights, external_path],
        );

        assert!(!summary.requires_full_scope);
        assert!(summary.model_ids.contains("llm/llama/model-b"));
        assert!(!summary.model_ids.contains("llm/llama/model-a"));
    }

    #[tokio::test]
    async fn temporary_import_events_do_not_admit_model_reconciliation() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let root = primary.model_library.library_root();
        let stage = root.join(".tmp_import_discovery-regression");
        let config = stage.join("config/tokenizer_config.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, b"{}").unwrap();
        let paths = vec![stage.clone(), config.clone(), stage.join("metadata.json")];
        let summary =
            classify_watcher_changes(root, &primary.watcher_write_suppressor, paths.clone());

        notify_filesystem_changes(primary.clone(), paths).await;
        primary.runtime_tasks.shutdown_owned().await.unwrap();
        assert!(summary.model_ids.is_empty(), "{:?}", summary.model_ids);
        assert!(!summary.requires_full_scope);
        assert!(!primary
            .reconciliation
            .lock_state()
            .models
            .contains_key(".tmp_import_discovery-regression/config/tokenizer_config.json"));
        assert!(primary.model_library.index().list_all().unwrap().is_empty());
        assert_eq!(std::fs::read(config).unwrap(), b"{}");
    }

    /// Starting, scanning, reconciling and rebuilding an unchanged library any
    /// number of times leaves the index file byte for byte as large, with the
    /// same rows and the same row numbers.
    #[tokio::test]
    async fn an_unchanged_library_never_grows_its_index() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let inputs = ReconciliationInputs::from(primary.as_ref());
        let library = &primary.model_library;
        let add = |id: &str, files: &[(&str, &str)], metadata: Option<ModelMetadata>| {
            let dir = library.library_root().join(id);
            std::fs::create_dir_all(&dir).unwrap();
            for (name, content) in files {
                std::fs::write(dir.join(name), content).unwrap();
            }
            if let Some(mut metadata) = metadata {
                let parts: Vec<_> = id.split('/').collect();
                metadata.model_id = Some(id.into());
                metadata.model_type = Some(parts[0].into());
                metadata.family = Some(parts[1].into());
                metadata.cleaned_name = Some(parts[2].into());
                metadata.official_name = Some(parts[2].into());
                std::fs::write(
                    dir.join("metadata.json"),
                    serde_json::to_vec(&metadata).unwrap(),
                )
                .unwrap();
            }
            dir
        };
        let two_hashes = ModelMetadata {
            hashes: Some(crate::models::ModelHashes {
                sha256: Some("aa".into()),
                blake3: Some("bb".into()),
            }),
            ..Default::default()
        };
        add(
            "llm/family/plain",
            &[("model.gguf", "x")],
            Some(two_hashes.clone()),
        );
        add(
            "llm/family/edited",
            &[("model.gguf", "y")],
            Some(two_hashes),
        );
        // Pumas attaches this model's runtime binding by itself.
        add(
            "audio/kittenml/kitten-tts-mini-0_8",
            &[
                (
                    "config.json",
                    r#"{"name":"Kitten TTS Mini","model_file":"kitten.onnx","voices":"voices.npz",
                        "voice_aliases":{"Bella":"expr-voice-2-f","Leo":"expr-voice-5-m"}}"#,
                ),
                ("kitten.onnx", "onnx"),
                ("voices.npz", "voices"),
            ],
            Some(ModelMetadata {
                schema_version: Some(2),
                repo_id: Some("KittenML/kitten-tts-mini-0.8".into()),
                ..Default::default()
            }),
        );
        add(
            "llm/family/unfinished",
            &[
                ("model.gguf.part", "z"),
                (".pumas_download", r#"{"repo_id":"family/unfinished"}"#),
            ],
            None,
        );
        let gone = add(
            "llm/family/gone",
            &[("model.gguf", "w")],
            Some(ModelMetadata::default()),
        );
        library.rebuild_index().await.unwrap();
        library.index().give_person_records("llm/family/edited");
        std::fs::remove_dir_all(gone).unwrap();

        let path = library.index().db_path().to_path_buf();
        let round = || async {
            // What a start does to the index, then every pass over the library.
            drop(ModelIndex::new(&path).unwrap());
            library.rebuild_index().await.unwrap();
            library
                .deep_scan_rebuild(false, Some(|_| ()))
                .await
                .unwrap();
            let run = inputs.clone();
            primary
                .runtime_tasks
                .run_owned("reconcile everything", move |context| async move {
                    run_scope(
                        &run,
                        &context,
                        &ReconcileScope::AllModels,
                        false,
                        ReconcileIntent::Forced,
                    )
                    .await
                })
                .await
                .unwrap();
            library.index().checkpoint_wal().unwrap();
        };
        // The first rounds settle what a new library still has to learn.
        round().await;
        round().await;
        let observer = rusqlite::Connection::open(&path).unwrap();
        let observe = || {
            let number =
                |sql: &str| -> i64 { observer.query_row(sql, [], |row| row.get(0)).unwrap() };
            let mut tables = observer
                .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
                .unwrap();
            let mut rows: Vec<String> = tables
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|name| {
                    let name = name.unwrap();
                    format!(
                        "{name}: {}",
                        number(&format!("SELECT COUNT(*) FROM \"{name}\""))
                    )
                })
                .collect();
            let mut sequences = observer
                .prepare("SELECT name || ' at ' || seq FROM sqlite_sequence ORDER BY name")
                .unwrap();
            rows.extend(
                sequences
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .map(|row| row.unwrap()),
            );
            rows.push(format!(
                "bytes: {}",
                std::fs::metadata(&path).unwrap().len()
            ));
            rows
        };
        let before = observe();
        assert!(before.iter().any(|row| row == "models: 5"), "{before:?}");
        assert!(before
            .iter()
            .any(|row| row == "model_dependency_bindings: 2"));
        for _ in 0..10 {
            round().await;
        }
        assert_eq!(observe(), before);
        primary.runtime_tasks.shutdown_owned().await.unwrap();
    }

    /// A person's records survive every way a reconciliation finds a model's
    /// files gone; a row nobody edited is kept too, unless it only stood for
    /// a download that never finished.
    #[tokio::test]
    async fn reconciliation_never_drops_the_records_of_a_model_without_files() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let inputs = ReconciliationInputs::from(primary.as_ref());
        let library = &primary.model_library;
        let context = primary.runtime_tasks.clone();
        let index_row = |id: &str, match_source: &str| {
            let metadata = ModelMetadata {
                model_id: Some(id.into()),
                model_type: Some("llm".into()),
                match_source: Some(match_source.into()),
                ..Default::default()
            };
            library
                .upsert_index_from_metadata(&library.library_root().join(id), &metadata)
                .unwrap();
        };
        // No folder, an emptied folder, and a folder left with one shard.
        let cases = [
            ("llm/family/gone", None),
            ("llm/family/emptied", Some("notes.txt")),
            (
                "llm/family/one-shard",
                Some("model-00001-of-00002.safetensors"),
            ),
        ];
        for (id, file) in cases {
            index_row(id, "manual");
            library.index().give_person_records(id);
            if let Some(file) = file {
                let dir = library.library_root().join(id);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(file), b"x").unwrap();
            }
            let before = library.index().record_rows(id);
            let scope = id.to_string();
            let run = inputs.clone();
            context
                .run_owned("reconcile without files", move |context| async move {
                    reconcile_model_scope(&run, &context, &scope, true).await
                })
                .await
                .unwrap();
            assert_eq!(library.index().record_rows(id), before, "{id}");
        }

        // An unfinished download that is gone: a row with a person's records
        // stays, and one without them leaves the list.
        for (id, edited) in [
            ("llm/family/partial-edited", true),
            ("llm/family/partial", false),
        ] {
            index_row(id, "download_partial");
            if edited {
                library.index().give_person_records(id);
            }
            let before = library.index().record_rows(id);
            let candidate = PartialDownloadCandidate {
                model_id: id.into(),
                model_dir: library.library_root().join(id),
                repo_id: None,
                model_type_hint: None,
                pipeline_tag_hint: None,
                family: None,
                official_name: None,
                expected_files: Vec::new(),
                created_at: None,
            };
            let run = inputs.clone();
            context
                .run_owned("stage a partial that is gone", move |context| async move {
                    stage_partial_candidate(&run, &context, candidate).await
                })
                .await
                .unwrap();
            assert_eq!(library.index().record_rows(id), before, "{id}");
            assert_eq!(library.index().get(id).unwrap().is_some(), edited, "{id}");
        }
        primary.runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn unavailable_copied_publication_is_not_reclassified_or_an_owner_failure() {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let id = "llm/family/pending";
        let model_dir = primary.model_library.library_root().join(id);
        std::fs::create_dir_all(&model_dir).unwrap();
        let metadata = ModelMetadata {
            model_id: Some(id.into()),
            model_type: Some("llm".into()),
            import_publication: Some(crate::models::ImportPublicationIdentity {
                version: 1,
                id: uuid::Uuid::new_v4().to_string(),
                confirmed: false,
            }),
            import_state: Some(crate::models::ImportState::Pending),
            validation_state: Some(crate::models::AssetValidationState::Invalid),
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&metadata).unwrap();
        std::fs::write(model_dir.join("metadata.json"), &bytes).unwrap();

        let authority = primary.model_library.mutation_authority().unwrap();
        let producer = authority.root().try_acquire_execution_grant().unwrap();
        assert!(reconcile_on_demand(
            primary,
            ReconcileScope::Model(id.into()),
            "active-publication-regression",
        )
        .await
        .unwrap());
        assert!(primary.model_library.index().get(id).unwrap().is_none());
        assert!(
            primary
                .reconciliation
                .lock_state()
                .models
                .get(id)
                .unwrap()
                .dirty
        );
        drop(producer);

        assert!(reconcile_on_demand(
            primary,
            ReconcileScope::Model(id.into()),
            "pending-publication-regression",
        )
        .await
        .unwrap());
        let record = primary.model_library.index().get(id).unwrap().unwrap();
        assert!(!crate::models::copied_import_ready_value(&record.metadata));
        assert_eq!(
            std::fs::read(model_dir.join("metadata.json")).unwrap(),
            bytes
        );
        primary.runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[test]
    fn temporary_import_events_are_hidden_at_every_layout_depth_but_publication_is_visible() {
        let root = Path::new("/library");
        let suppressor = WatcherWriteSuppressor::new(WATCHER_WRITE_SUPPRESSION_TTL);
        let staged = [
            ".tmp_import_one/config/tokenizer_config.json",
            "llm/.tmp_import_two/config/tokenizer_config.json",
            "llm/family/.tmp_import_three/metadata.json",
            "llm/family/model/.tmp_import_four/weights.gguf",
        ];
        let summary = classify_watcher_changes(
            root,
            &suppressor,
            staged.iter().map(|path| root.join(path)).collect(),
        );
        assert!(summary.model_ids.is_empty(), "{:?}", summary.model_ids);
        assert!(!summary.requires_full_scope);

        let summary = classify_watcher_changes(
            root,
            &suppressor,
            vec![
                root.join("llm/family/model"),
                root.join("llm/family/model/config/tokenizer_config.json"),
            ],
        );
        assert_eq!(
            summary.model_ids,
            HashSet::from(["llm/family/model".into()])
        );
        assert!(!summary.requires_full_scope);
    }

    #[tokio::test]
    async fn prefixed_payload_modification_marks_model_dirty_amid_staging_events() {
        assert_prefixed_payload_event_marks_model_dirty(false).await;
    }

    #[tokio::test]
    async fn prefixed_payload_removal_marks_model_dirty_amid_staging_events() {
        assert_prefixed_payload_event_marks_model_dirty(true).await;
    }

    async fn assert_prefixed_payload_event_marks_model_dirty(remove: bool) {
        let temp = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp.path(), None).await;
        let primary = api.primary();
        let root = primary.model_library.library_root();
        let model_id = "llm/family/model";
        let payload = root.join(model_id).join(".tmp_import_weights.gguf");
        let auxiliary = root.join(model_id).join("config/.tmp_import_settings.json");
        let stage = root.join(".tmp_import_payload-regression");
        let staged_config = stage.join("config/tokenizer_config.json");
        let nested_stage = root.join("llm/family/staging-only/.tmp_import_nested");
        let nested_payload = nested_stage.join("weights.gguf");
        for path in [&payload, &auxiliary, &staged_config, &nested_payload] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"before").unwrap();
        }
        let mut paths = vec![stage.clone(), staged_config, nested_payload];
        if remove {
            std::fs::remove_file(&payload).unwrap();
            std::fs::remove_file(&auxiliary).unwrap();
            std::fs::remove_dir_all(&stage).unwrap();
            std::fs::remove_dir_all(&nested_stage).unwrap();
        } else {
            std::fs::write(&payload, b"modified").unwrap();
            std::fs::write(&auxiliary, b"modified").unwrap();
            paths.push(nested_stage);
        }
        let staged_summary =
            classify_watcher_changes(root, &primary.watcher_write_suppressor, paths.clone());
        assert!(staged_summary.model_ids.is_empty());
        assert!(!staged_summary.requires_full_scope);

        // A real reconciliation may already be active when the watcher delivers
        // this batch. Hold its token so the dirty mark cannot be consumed before
        // we inspect it; this fixture does not start an OS watcher.
        let StartOutcome::Started(run) = primary
            .reconciliation
            .try_start(&ReconcileScope::AllModels, ReconcileIntent::Forced)
            .await
        else {
            panic!("fixture must admit initial run")
        };
        paths.extend([payload, auxiliary]);
        let summary =
            classify_watcher_changes(root, &primary.watcher_write_suppressor, paths.clone());
        assert_eq!(summary.model_ids, HashSet::from([model_id.to_string()]));
        assert!(!summary.requires_full_scope);
        notify_filesystem_changes(primary.clone(), paths).await;
        {
            let state = primary.reconciliation.lock_state();
            assert_eq!(state.models.len(), 1);
            assert!(state.models.get(model_id).unwrap().dirty);
            assert!(!state.all.dirty);
        }
        run.finish_success(chrono::Utc::now().to_rfc3339()).await;
        primary.runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[test]
    fn test_non_fatal_reclassify_error_classification() {
        let native_collision = PumasError::io_with_path(
            std::io::Error::from(std::io::ErrorKind::AlreadyExists),
            Path::new("/library/occupied"),
        );
        assert!(is_non_fatal_reclassify_error(&native_collision));
        assert!(!is_non_fatal_reclassify_error(&PumasError::io_with_path(
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            Path::new("/library/occupied"),
        )));
        assert!(!is_non_fatal_reclassify_error(&PumasError::Other(
            "Cannot reclassify: destination already exists".into(),
        )));
    }

    #[test]
    fn test_select_partial_model_type_prefers_reranker_resolution() {
        let temp = TempDir::new().unwrap();
        let index = crate::index::ModelIndex::new(temp.path().join("models.db")).unwrap();
        let model_dir = temp
            .path()
            .join("llm")
            .join("qwen3")
            .join("qwen3-reranker-4b");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["Qwen3ForRewardModel"],"model_type":"qwen3"}"#,
        )
        .unwrap();

        let selected = select_partial_model_type(
            &index,
            &model_dir,
            Some("llm"),
            Some("text-ranking"),
            Some("llm"),
        )
        .unwrap();
        assert_eq!(selected.model_type.as_deref(), Some("reranker"));
        assert_eq!(
            selected.source.as_deref(),
            Some("model-type-reranker-disambiguation-guard")
        );
    }

    #[test]
    fn test_select_partial_model_type_uses_model_type_hint_fallback() {
        let temp = TempDir::new().unwrap();
        let index = crate::index::ModelIndex::new(temp.path().join("models.db")).unwrap();
        let model_dir = temp.path().join("unknown").join("family").join("partial");
        std::fs::create_dir_all(&model_dir).unwrap();

        let selected =
            select_partial_model_type(&index, &model_dir, Some("llm"), None, Some("audio"))
                .unwrap();
        assert_eq!(selected.model_type.as_deref(), Some("audio"));
        assert_eq!(
            selected.source.as_deref(),
            Some("download-partial-model-type-hint")
        );
    }

    #[test]
    fn test_select_partial_model_type_uses_path_fallback() {
        let temp = TempDir::new().unwrap();
        let index = crate::index::ModelIndex::new(temp.path().join("models.db")).unwrap();
        let model_dir = temp.path().join("embedding").join("family").join("partial");
        std::fs::create_dir_all(&model_dir).unwrap();

        let selected =
            select_partial_model_type(&index, &model_dir, Some("embedding"), None, None).unwrap();
        assert_eq!(selected.model_type.as_deref(), Some("embedding"));
        assert_eq!(
            selected.source.as_deref(),
            Some("download-partial-path-fallback")
        );
    }

    #[test]
    fn test_apply_partial_reranker_name_override_for_llm_partial() {
        let candidate = PartialDownloadCandidate {
            model_id: "llm/forturne/qwen3-reranker-4b-nvfp4".to_string(),
            model_dir: PathBuf::from("/tmp/llm/forturne/qwen3-reranker-4b-nvfp4"),
            repo_id: Some("Forturne/Qwen3-Reranker-4B-NVFP4".to_string()),
            model_type_hint: Some("llm".to_string()),
            pipeline_tag_hint: Some("text-generation".to_string()),
            family: Some("forturne".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            expected_files: vec![],
            created_at: None,
        };

        let selected = PartialModelTypeSelection {
            model_type: Some("llm".to_string()),
            source: Some("model-type-resolver-arch-config-rules".to_string()),
            confidence: Some(1.0),
            review_reasons: vec![],
        };

        let overridden = apply_partial_reranker_name_override(selected, &candidate);
        assert_eq!(overridden.model_type.as_deref(), Some("reranker"));
        assert_eq!(
            overridden.source.as_deref(),
            Some("download-partial-reranker-name-override")
        );
        assert!(overridden
            .review_reasons
            .iter()
            .any(|reason| reason == "model-type-overridden-by-name-hint"));
    }

    #[test]
    fn test_partial_metadata_timestamps_remain_stable_when_staging_is_unchanged() {
        let existing = ModelMetadata {
            model_id: Some("llm/test/partial".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Partial".to_string()),
            cleaned_name: Some("partial".to_string()),
            expected_files: Some(vec!["model.gguf".to_string()]),
            match_source: Some("download_partial".to_string()),
            added_date: Some("2026-03-10T00:00:00Z".to_string()),
            updated_date: Some("2026-03-10T00:00:00Z".to_string()),
            ..Default::default()
        };
        let mut staged = existing.clone();

        apply_stable_partial_metadata_timestamps(
            &mut staged,
            Some(&existing),
            Some(&"2026-03-10T00:00:00Z".to_string()),
            "2026-03-12T00:00:00Z",
        );

        assert_eq!(staged.added_date, existing.added_date);
        assert_eq!(staged.updated_date, existing.updated_date);
    }

    #[test]
    fn test_partial_metadata_updated_date_stays_stable_after_initial_stage() {
        let existing = ModelMetadata {
            model_id: Some("llm/test/partial".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Partial".to_string()),
            cleaned_name: Some("partial".to_string()),
            expected_files: Some(vec!["model.gguf".to_string()]),
            match_source: Some("download_partial".to_string()),
            added_date: Some("2026-03-10T00:00:00Z".to_string()),
            updated_date: Some("2026-03-10T00:00:00Z".to_string()),
            ..Default::default()
        };
        let mut staged = existing.clone();
        staged.expected_files = Some(vec!["config.json".to_string(), "model.gguf".to_string()]);

        apply_stable_partial_metadata_timestamps(
            &mut staged,
            Some(&existing),
            Some(&"2026-03-10T00:00:00Z".to_string()),
            "2026-03-12T00:00:00Z",
        );

        assert_eq!(staged.added_date, existing.added_date);
        assert_eq!(staged.updated_date, existing.updated_date);
    }

    #[test]
    fn test_partial_lookup_hints_reuse_existing_sqlite_values() {
        let existing = ModelMetadata {
            expected_files: Some(vec!["model.gguf".to_string(), "config.json".to_string()]),
            pipeline_tag: Some("text-generation".to_string()),
            ..Default::default()
        };
        let mut candidate = PartialDownloadCandidate {
            model_id: "reranker/forturne/qwen3-reranker-4b-nvfp4".to_string(),
            model_dir: PathBuf::from("/tmp/reranker/forturne/qwen3-reranker-4b-nvfp4"),
            repo_id: Some("Forturne/Qwen3-Reranker-4B-NVFP4".to_string()),
            model_type_hint: Some("llm".to_string()),
            pipeline_tag_hint: None,
            family: Some("forturne".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            expected_files: Vec::new(),
            created_at: None,
        };

        reuse_existing_partial_lookup_hints(&mut candidate, Some(&existing));

        assert_eq!(
            candidate.expected_files,
            vec!["model.gguf".to_string(), "config.json".to_string()]
        );
        assert_eq!(
            candidate.pipeline_tag_hint.as_deref(),
            Some("text-generation")
        );
    }
}
