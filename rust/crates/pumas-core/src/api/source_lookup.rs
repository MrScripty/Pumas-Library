//! Automatic one-time background lookup of records without an identified
//! source.
//!
//! Every record whose source is not established (`pending_online_lookup`, a
//! copied import, or a match weaker than bytes) and that no lookup has
//! answered yet is re-identified once, through the same path as
//! `reidentify_imported_models`:
//!
//! - a byte-confirmed source is applied (`applied`);
//! - ambiguous or weaker matches are recorded for the user (`needs_confirmation`),
//!   never applied;
//! - no match is recorded as `lookup_not_found` with when and why, and is not
//!   retried automatically (a manual re-identification still can);
//! - offline, rate-limited or busy records are deferred and retried later
//!   with backoff; that is never "not found".
//!
//! Records are looked up [`BACKGROUND_LOOKUP_CONCURRENCY`] at a time. Writes
//! go through the library's write lock and wait for it. Progress is kept in
//! memory for [`SourceLookupService::status`] and the answer is persisted on
//! each record (`source_lookup`).

use super::import_source::{is_selected, reidentify_record, RecordSelection, ReidentifyOptions};
use crate::error::PumasError;
use crate::model_library::{HuggingFaceClient, ModelLibrary};
use crate::models::{
    BackgroundLookupCounts, BackgroundLookupModel, BackgroundLookupState, BackgroundLookupStatus,
    ModelMetadata, SourceLookupState,
};
use futures::StreamExt;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// Records looked up at once. One keeps the Hub request rate of the
/// background work at that of a single user.
pub(crate) const BACKGROUND_LOOKUP_CONCURRENCY: usize = 1;

/// When library updates arrive in a burst, they are collected for this long
/// before the next pass.
const UPDATE_DEBOUNCE: Duration = Duration::from_secs(2);

/// How long the loop sleeps when nothing is deferred; updates wake it.
const IDLE_WAIT: Duration = Duration::from_secs(3600);

/// Timing of the background lookup.
#[derive(Debug, Clone)]
pub(crate) struct LookupTiming {
    /// Delay after startup, so the lookup does not compete with startup work.
    pub startup_delay: Duration,
    /// First retry delay of a deferred record; doubled per deferral.
    pub first_retry: Duration,
    /// Longest retry delay.
    pub max_retry: Duration,
}

impl Default for LookupTiming {
    fn default() -> Self {
        Self {
            startup_delay: Duration::from_secs(30),
            first_retry: Duration::from_secs(10 * 60),
            max_retry: Duration::from_secs(6 * 60 * 60),
        }
    }
}

#[derive(Default)]
struct ServiceState {
    models: BTreeMap<String, BackgroundLookupModel>,
    /// Deferred records: when they may run again and their current backoff.
    deferred: BTreeMap<String, (Instant, Duration)>,
    last_pass_at: Option<String>,
}

/// In-memory owner of the background lookup's progress.
#[derive(Default)]
pub(crate) struct SourceLookupService {
    enabled: AtomicBool,
    state: Mutex<ServiceState>,
}

impl SourceLookupService {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ServiceState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Snapshot for observers.
    pub(crate) fn status(&self) -> BackgroundLookupStatus {
        let state = self.lock();
        let mut counts = BackgroundLookupCounts::default();
        for model in state.models.values() {
            match model.state {
                BackgroundLookupState::Queued => counts.queued += 1,
                BackgroundLookupState::Running => counts.running += 1,
                BackgroundLookupState::Applied => counts.applied += 1,
                BackgroundLookupState::LookupNotFound => counts.lookup_not_found += 1,
                BackgroundLookupState::NeedsConfirmation => counts.needs_confirmation += 1,
                BackgroundLookupState::Deferred => counts.deferred += 1,
                BackgroundLookupState::Failed => counts.failed += 1,
            }
        }
        BackgroundLookupStatus {
            enabled: self.enabled.load(Ordering::SeqCst),
            concurrency: BACKGROUND_LOOKUP_CONCURRENCY,
            counts,
            models: state.models.values().cloned().collect(),
            last_pass_at: state.last_pass_at.clone(),
        }
    }

    fn set(
        &self,
        model_id: &str,
        state: BackgroundLookupState,
        reason: Option<String>,
        retry_at: Option<String>,
    ) {
        self.lock().models.insert(
            model_id.to_string(),
            BackgroundLookupModel {
                model_id: model_id.to_string(),
                state,
                reason,
                retry_at,
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        );
    }

    fn defer(
        &self,
        model_id: &str,
        state: BackgroundLookupState,
        reason: String,
        timing: &LookupTiming,
    ) {
        let backoff = {
            let mut inner = self.lock();
            let backoff = inner
                .deferred
                .get(model_id)
                .map(|(_, previous)| (*previous * 2).min(timing.max_retry))
                .unwrap_or(timing.first_retry);
            inner
                .deferred
                .insert(model_id.to_string(), (Instant::now() + backoff, backoff));
            backoff
        };
        let retry_at = chrono::Utc::now()
            + chrono::Duration::from_std(backoff).unwrap_or(chrono::Duration::zero());
        self.set(model_id, state, Some(reason), Some(retry_at.to_rfc3339()));
    }

    fn deferred_until(&self, model_id: &str) -> Option<Instant> {
        self.lock().deferred.get(model_id).map(|(at, _)| *at)
    }

    fn next_retry_in(&self) -> Option<Duration> {
        let now = Instant::now();
        self.lock()
            .deferred
            .values()
            .map(|(at, _)| at.saturating_duration_since(now))
            .min()
    }

    fn settle(&self, model_id: &str) {
        self.lock().deferred.remove(model_id);
    }

    /// Forget retries of records that are no longer eligible (deleted, or
    /// answered by a user), so an expired retry cannot keep the loop busy.
    fn retain_deferred(&self, eligible: &std::collections::BTreeSet<String>) {
        let mut state = self.lock();
        let stale = state
            .deferred
            .keys()
            .filter(|model_id| !eligible.contains(*model_id))
            .cloned()
            .collect::<Vec<_>>();
        for model_id in stale {
            state.deferred.remove(&model_id);
            if state.models.get(&model_id).is_some_and(|model| {
                matches!(
                    model.state,
                    BackgroundLookupState::Deferred | BackgroundLookupState::Failed
                )
            }) {
                state.models.remove(&model_id);
            }
        }
    }
}

/// Whether a failure is transient: offline, rate-limited, a busy library.
fn is_transient(error: &PumasError) -> bool {
    matches!(
        error,
        PumasError::Network { .. }
            | PumasError::Timeout(_)
            | PumasError::RateLimited { .. }
            | PumasError::DownloadRootBusy
            | PumasError::Io { .. }
    )
}

/// Records the automatic lookup would consider, from the index projection.
async fn eligible_records(library: &ModelLibrary) -> crate::Result<Vec<String>> {
    Ok(library
        .list_models()
        .await?
        .into_iter()
        .filter(|record| !record.files_missing())
        .filter(|record| {
            serde_json::from_value::<ModelMetadata>(record.metadata.clone())
                .is_ok_and(|metadata| is_selected(&metadata, RecordSelection::NeverLookedUp))
        })
        .map(|record| record.id)
        .collect())
}

/// Look up one record and record the answer.
async fn look_up(
    service: &SourceLookupService,
    library: &Arc<ModelLibrary>,
    client: &HuggingFaceClient,
    timing: &LookupTiming,
    model_id: String,
) {
    service.set(&model_id, BackgroundLookupState::Running, None, None);
    let options = ReidentifyOptions {
        dry_run: false,
        automatic: true,
        claim: None,
        selection: RecordSelection::NeverLookedUp,
    };
    match reidentify_record(client, library, &model_id, options).await {
        Ok(None) => {
            // Answered or changed elsewhere since the pass listed it.
            service.settle(&model_id);
            service.lock().models.remove(&model_id);
        }
        Ok(Some(item)) => match item.lookup {
            Some(lookup) => {
                service.settle(&model_id);
                let state = match lookup.state {
                    SourceLookupState::Applied => BackgroundLookupState::Applied,
                    SourceLookupState::LookupNotFound => BackgroundLookupState::LookupNotFound,
                    SourceLookupState::NeedsConfirmation => {
                        BackgroundLookupState::NeedsConfirmation
                    }
                };
                service.set(&model_id, state, Some(lookup.reason), None);
            }
            None => service.defer(
                &model_id,
                BackgroundLookupState::Deferred,
                item.reasons.join("; "),
                timing,
            ),
        },
        Err(error) => {
            let state = if is_transient(&error) {
                BackgroundLookupState::Deferred
            } else {
                BackgroundLookupState::Failed
            };
            tracing::info!("Background source lookup of {model_id} deferred: {error}");
            service.defer(&model_id, state, error.to_string(), timing);
        }
    }
}

/// One pass over every eligible record that is not waiting for a retry.
pub(crate) async fn run_pass(
    service: &SourceLookupService,
    library: &Arc<ModelLibrary>,
    client: &HuggingFaceClient,
    timing: &LookupTiming,
) {
    let records = match eligible_records(library).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!("Background source lookup could not list the library: {error}");
            return;
        }
    };
    service.retain_deferred(&records.iter().cloned().collect());
    let now = Instant::now();
    let due = records
        .into_iter()
        .filter(|model_id| {
            service
                .deferred_until(model_id)
                .is_none_or(|retry_at| retry_at <= now)
        })
        .collect::<Vec<_>>();
    for model_id in &due {
        service.set(model_id, BackgroundLookupState::Queued, None, None);
    }
    futures::stream::iter(due)
        .map(|model_id| look_up(service, library, client, timing, model_id))
        .buffer_unordered(BACKGROUND_LOOKUP_CONCURRENCY)
        .collect::<Vec<()>>()
        .await;
    service.lock().last_pass_at = Some(chrono::Utc::now().to_rfc3339());
}

/// Run the background lookup until dropped (aborted at shutdown).
pub(crate) async fn run(
    service: Arc<SourceLookupService>,
    library: Arc<ModelLibrary>,
    client: Arc<HuggingFaceClient>,
    timing: LookupTiming,
) {
    use tokio::sync::broadcast::error::RecvError;

    service.enabled.store(true, Ordering::SeqCst);
    let mut updates = library.index().subscribe_model_library_update_events();
    tokio::time::sleep(timing.startup_delay).await;
    loop {
        run_pass(&service, &library, &client, &timing).await;
        let wait = service.next_retry_in().unwrap_or(IDLE_WAIT);
        tokio::select! {
            received = updates.recv() => {
                if matches!(received, Err(RecvError::Closed)) {
                    return;
                }
                // Collect the rest of a burst (an import writes several times).
                tokio::time::sleep(UPDATE_DEBOUNCE).await;
                while updates.try_recv().is_ok() {}
            }
            _ = tokio::time::sleep(wait) => {}
        }
    }
}
