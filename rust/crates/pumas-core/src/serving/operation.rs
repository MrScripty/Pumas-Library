//! Invocation-owned load admission and cancellation projection.
//!
//! The mutex covers canonical loaded state, projected work and admission together.
//! A cancelled request retains uncertainty, never a detached cleanup task.
use std::sync::{Arc, Mutex};

use super::{bump_snapshot_cursor, ServingService};
use crate::models::{
    FailedUnload, LoadInProgress, ModelServeError, ModelServeErrorCode, RuntimeProfileId,
    ServeModelRequest, ServedModelLoadState, ServedModelStatus, ServingStatusSnapshot,
    ServingStatusUpdateFeed, UnloadInProgress,
};
use tokio::sync::{broadcast, watch};

#[derive(Debug)]
pub(super) struct ServingState {
    pub snapshot: ServingStatusSnapshot,
    pending: Vec<PendingLoad>,
    unloading: Vec<Unload>,
    /// The last of each model, until it is loaded or unloaded anew.
    failed_unloads: Vec<FailedUnload>,
    next_token: u64,
}

#[derive(Debug)]
struct PendingLoad {
    token: u64,
    status: ServedModelStatus,
    valid: bool,
    active: bool,
    started_at: String,
    can_be_stopped: bool,
    /// Its owner wants it to end. The operation listens until it is over.
    stop: watch::Sender<bool>,
}

impl PendingLoad {
    fn reserves_target(&self) -> bool {
        self.active
            || self
                .status
                .last_error
                .as_ref()
                .is_some_and(|error| error.code == ModelServeErrorCode::Unknown)
    }
}

impl ServingState {
    pub fn new() -> Self {
        Self {
            snapshot: ServingStatusSnapshot::empty(),
            pending: Vec::new(),
            unloading: Vec::new(),
            failed_unloads: Vec::new(),
            next_token: 0,
        }
    }

    pub fn project(&self) -> ServingStatusSnapshot {
        let mut snapshot = self.snapshot.clone();
        snapshot.served_models.extend(
            self.pending
                .iter()
                .filter(|load| {
                    load.valid
                        && (load.reserves_target()
                            || !self
                                .snapshot
                                .served_models
                                .iter()
                                .any(|row| same_target(&load.status, row)))
                })
                .map(|load| load.status.clone()),
        );
        for row in &mut snapshot.served_models {
            let mut unloads = self.unloading.iter();
            if row.load_state == ServedModelLoadState::Loaded
                && unloads.any(|unload| unload.is_of(row))
            {
                row.load_state = ServedModelLoadState::Unloading;
            }
        }
        let running = self.pending.iter().filter(|load| load.valid && load.active);
        snapshot.loads = running
            .map(|load| LoadInProgress {
                model_id: load.status.model_id.clone(),
                profile_id: load.status.profile_id.clone(),
                started_at: load.started_at.clone(),
                can_be_stopped: load.can_be_stopped,
            })
            .collect();
        let told = self
            .unloading
            .iter()
            .filter_map(|unload| unload.told.clone());
        snapshot.unloads = told.collect();
        let failed = self.failed_unloads.iter().filter(|failed| {
            let mut rows = snapshot.served_models.iter();
            rows.any(|row| {
                row.load_state == ServedModelLoadState::Loaded
                    && row.model_id == failed.model_id
                    && row.profile_id == failed.profile_id
            })
        });
        let mut failed_unloads: Vec<_> = failed.cloned().collect();
        for failed in &mut failed_unloads {
            // Others may have come or gone since.
            if !failed.force_also_stops.is_empty() {
                failed.force_also_stops =
                    snapshot.others_in_runtime(&failed.model_id, &failed.profile_id);
            }
        }
        snapshot.failed_unloads = failed_unloads;
        super::refresh_endpoint(&mut snapshot);
        snapshot
    }

    /// A model that comes again is not one that stayed.
    pub(super) fn forget_failed_unloads_of_gone(&mut self) {
        let rows = &self.snapshot.served_models;
        self.failed_unloads.retain(|failed| {
            let mut rows = rows.iter();
            rows.any(|row| row.model_id == failed.model_id && row.profile_id == failed.profile_id)
        });
    }

    fn forget_failed_unload(&mut self, model_id: &str, profile_id: &RuntimeProfileId) {
        self.failed_unloads
            .retain(|failed| failed.model_id != model_id || failed.profile_id != *profile_id);
    }

    pub(super) fn reserves_target(&self, row: &ServedModelStatus) -> bool {
        self.pending
            .iter()
            .any(|load| load.valid && load.reserves_target() && same_target(&load.status, row))
    }

    /// Whether another model has the name of this one, or is being loaded with it.
    pub(super) fn name_is_anothers(&self, row: &ServedModelStatus) -> bool {
        let loads = self.pending.iter().filter(|load| load.reserves_target());
        let served = self.snapshot.served_models.iter().filter(|row| holds(row));
        served
            .chain(loads.map(|load| &load.status))
            .any(|other| !same_target(other, row) && same_gateway_alias(other, row))
    }

    /// A fresh provider observation supersedes a settled, known failure only.
    /// Active and uncertain receipts remain owned by their original invocation.
    pub(super) fn retire_settled_failure(&mut self, row: &ServedModelStatus) {
        self.pending
            .retain(|load| load.reserves_target() || !same_target(&load.status, row));
    }

    /// The last start of the row's model, when that is what is left of it.
    pub(super) fn former_start(&self, row: &ServedModelStatus) -> Option<&ServedModelStatus> {
        let mut ended = self.pending.iter().filter(|load| !load.active);
        ended
            .find(|load| same_target(&load.status, row))
            .map(|load| &load.status)
    }

    /// The loads on a profile that ended without anyone knowing their outcome.
    pub(super) fn unknown_loads(&self, profile_id: &RuntimeProfileId) -> Vec<UnknownLoad> {
        let ended = self.pending.iter().filter(|load| {
            load.status.profile_id == *profile_id && !load.active && load.reserves_target()
        });
        ended
            .map(|load| UnknownLoad {
                token: load.token,
                model_id: load.status.model_id.clone(),
            })
            .collect()
    }

    /// The runtime told what became of a load that ended without anyone knowing.
    /// It failed, as far as its caller goes, and reserves nothing any more.
    pub(super) fn settle_unknown_load(&mut self, unknown: &UnknownLoad) -> bool {
        let mut settled = false;
        for load in &mut self.pending {
            if load.token == unknown.token && !load.active && load.reserves_target() {
                if let Some(error) = &mut load.status.last_error {
                    error.code = ModelServeErrorCode::ProviderLoadFailed;
                }
                settled = true;
            }
        }
        settled
    }

    pub fn invalidate_profile(&mut self, profile_id: &RuntimeProfileId) -> bool {
        let mut changed = false;
        self.pending.retain_mut(|load| {
            if &load.status.profile_id != profile_id {
                return true;
            }
            changed |= load.valid;
            load.valid = false;
            load.stop.send_replace(true);
            load.active
        });
        changed
    }
}

/// A load that ended without anyone knowing its outcome.
#[derive(Debug)]
pub(super) struct UnknownLoad {
    token: u64,
    pub(super) model_id: String,
}

/// A model that is being unloaded.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Unload {
    token: u64,
    model_id: String,
    profile_id: RuntimeProfileId,
    started_at: String,
    /// What is shown of one that waits for responses.
    told: Option<UnloadInProgress>,
}

impl Unload {
    fn is_of(&self, row: &ServedModelStatus) -> bool {
        row.model_id == self.model_id && row.profile_id == self.profile_id
    }
}

/// While this lives, the model is shown as unloading and not as loaded, whatever
/// is observed of it, so nobody sends it a request. Afterwards what is known of
/// it counts again: it is off the list, or loaded as before.
#[must_use]
#[derive(Debug)]
pub struct ServingUnload {
    state: Arc<Mutex<ServingState>>,
    updates: broadcast::Sender<ServingStatusUpdateFeed>,
    token: u64,
}

impl ServingUnload {
    /// Show what the unload waits for, and whether it was forced. `also_stops`:
    /// the other models in the same runtime process.
    pub fn tell(&self, waits_for: u32, also_stops: Vec<String>, forced: bool) {
        let cursor = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let mut unloads = state.unloading.iter_mut();
            let Some(unload) = unloads.find(|unload| unload.token == self.token) else {
                return;
            };
            let now = Some(UnloadInProgress {
                model_id: unload.model_id.clone(),
                profile_id: unload.profile_id.clone(),
                started_at: unload.started_at.clone(),
                waits_for,
                also_stops,
                forced,
            });
            if unload.told == now {
                return;
            }
            unload.told = now;
            bump_snapshot_cursor(&mut state.snapshot);
            state.snapshot.cursor.clone()
        };
        let _ = self
            .updates
            .send(ServingStatusUpdateFeed::snapshot_required(cursor));
    }

    /// The model stays. Why is shown until it is loaded or unloaded anew.
    pub fn failed(self, reason: &str, force_also_stops: &[String]) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let mut unloads = state.unloading.iter();
        let failed = unloads
            .find(|unload| unload.token == self.token)
            .map(|unload| FailedUnload {
                model_id: unload.model_id.clone(),
                profile_id: unload.profile_id.clone(),
                failed_at: chrono::Utc::now().to_rfc3339(),
                reason: reason.to_owned(),
                force_also_stops: force_also_stops.to_vec(),
            });
        // The end of the unload publishes it.
        state.failed_unloads.extend(failed);
        state.forget_failed_unloads_of_gone();
    }
}

impl Drop for ServingUnload {
    fn drop(&mut self) {
        let cursor = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            state.unloading.retain(|unload| unload.token != self.token);
            bump_snapshot_cursor(&mut state.snapshot);
            state.snapshot.cursor.clone()
        };
        let _ = self
            .updates
            .send(ServingStatusUpdateFeed::snapshot_required(cursor));
    }
}

/// Exact invocation receipt. Dropping unfinished work publishes explicit uncertainty.
/// Receipts are deliberately neither cloneable nor constructible by adapters.
#[derive(Debug)]
pub struct ServingLoadOperation {
    state: Arc<Mutex<ServingState>>,
    updates: broadcast::Sender<ServingStatusUpdateFeed>,
    token: u64,
    stop: watch::Receiver<bool>,
}

impl ServingService {
    /// Stop a load that is under way, and wait until it is over. `false` when
    /// there is none that can be stopped.
    pub(crate) async fn stop_load(
        &self,
        model_id: &str,
        profile_id: Option<&RuntimeProfileId>,
    ) -> bool {
        let stop = {
            let state = self.state.lock().expect("serving state poisoned");
            let mut loads = state.pending.iter();
            let load = loads.find(|load| {
                let on_it = profile_id.is_none_or(|id| *id == load.status.profile_id);
                load.active && load.can_be_stopped && load.status.model_id == model_id && on_it
            });
            load.map(|load| load.stop.clone())
        };
        let Some(stop) = stop else {
            return false;
        };
        stop.send_replace(true);
        stop.closed().await;
        true
    }

    /// This model is about to be unloaded.
    pub fn begin_unload(&self, model_id: &str, profile_id: &RuntimeProfileId) -> ServingUnload {
        let (token, cursor) = {
            let mut state = self.state.lock().expect("serving state poisoned");
            state.next_token += 1;
            let token = state.next_token;
            state.forget_failed_unload(model_id, profile_id);
            state.unloading.push(Unload {
                token,
                model_id: model_id.to_owned(),
                profile_id: profile_id.clone(),
                started_at: chrono::Utc::now().to_rfc3339(),
                told: None,
            });
            bump_snapshot_cursor(&mut state.snapshot);
            (token, state.snapshot.cursor.clone())
        };
        self.publish_feed(ServingStatusUpdateFeed::snapshot_required(cursor));
        ServingUnload {
            state: self.state.clone(),
            updates: self.updates.clone(),
            token,
        }
    }

    pub(crate) fn is_unloading(&self, model_id: &str, profile_id: &RuntimeProfileId) -> bool {
        let state = self.state.lock().expect("serving state poisoned");
        let mut unloads = state.unloading.iter();
        unloads.any(|unload| unload.model_id == model_id && unload.profile_id == *profile_id)
    }

    /// Atomically reserve the target and gateway alias before any provider mutation.
    pub fn begin_load(
        &self,
        request: &ServeModelRequest,
    ) -> Result<ServingLoadOperation, ModelServeError> {
        let error = |code, message| request_error(request, code, message);
        let cursor = {
            let mut state = self.state.lock().map_err(|_| {
                error(
                    ModelServeErrorCode::Unknown,
                    "serving authority is unavailable",
                )
            })?;
            let status = pending_status(request);
            let served = state.snapshot.served_models.iter().filter(|row| holds(row));
            let targets = served.chain(
                state
                    .pending
                    .iter()
                    .filter(|load| {
                        load.active
                            || load
                                .status
                                .last_error
                                .as_ref()
                                .is_some_and(|error| error.code == ModelServeErrorCode::Unknown)
                    })
                    .map(|load| &load.status),
            );
            if targets.clone().any(|loaded| same_target(loaded, &status)) {
                return Err(error(
                    ModelServeErrorCode::InvalidRequest,
                    "model already has a loaded or unresolved serving operation on this profile",
                ));
            }
            let alias = super::gateway_alias::gateway_alias_key(
                super::gateway_alias::served_status_effective_gateway_alias(&status),
            );
            if targets.into_iter().any(|loaded| {
                super::gateway_alias::gateway_alias_key(
                    super::gateway_alias::served_status_effective_gateway_alias(loaded),
                ) == alias
            }) {
                return Err(error(
                    ModelServeErrorCode::DuplicateModelAlias,
                    "gateway model alias is reserved by another serving operation",
                ));
            }
            state.next_token = state.next_token.checked_add(1).ok_or_else(|| {
                error(
                    ModelServeErrorCode::Unknown,
                    "serving operation identity exhausted",
                )
            })?;
            let token = state.next_token;
            state
                .pending
                .retain(|load| !same_target(&load.status, &status));
            state.forget_failed_unload(&status.model_id, &status.profile_id);
            // What is left of it there is a failure, shown until now.
            let served = &mut state.snapshot.served_models;
            served.retain(|row| !same_target(row, &status));
            let (stop, stopped) = watch::channel(false);
            state.pending.push(PendingLoad {
                token,
                status,
                valid: true,
                active: true,
                started_at: chrono::Utc::now().to_rfc3339(),
                can_be_stopped: false,
                stop,
            });
            bump_snapshot_cursor(&mut state.snapshot);
            (token, stopped, state.snapshot.cursor.clone())
        };
        self.publish_feed(ServingStatusUpdateFeed::snapshot_required(cursor.2));
        Ok(ServingLoadOperation {
            state: self.state.clone(),
            updates: self.updates.clone(),
            token: cursor.0,
            stop: cursor.1,
        })
    }

    /// Publish only for this exact admission; managed process custody is checked in
    /// the same critical section as the operation receipt and loaded transition.
    pub(crate) fn record_loaded_model_for_operation(
        &self,
        operation: &ServingLoadOperation,
        status: ServedModelStatus,
        owned: Option<(
            &crate::runtime_profiles::RuntimeProfileProcessOwner,
            &crate::runtime_profiles::OwnedRuntimeProfileObservation,
        )>,
    ) -> crate::Result<ServingStatusSnapshot> {
        if !Arc::ptr_eq(&self.state, &operation.state) {
            return Err(stale_operation());
        }
        let profile_id = status.profile_id.clone();
        // Process observation (including listener attribution) precedes this
        // mutex. Every managed path orders process owner before serving state.
        let publish = || {
            let mut state = self.state.lock().map_err(|_| stale_operation())?;
            let index = state
                .pending
                .iter()
                .position(|load| {
                    load.token == operation.token
                        && load.valid
                        && load.active
                        && same_target(&load.status, &status)
                        && same_gateway_alias(&load.status, &status)
                })
                .ok_or_else(stale_operation)?;
            if status.load_state != ServedModelLoadState::Loaded {
                return Err(stale_operation());
            }
            state.pending.remove(index);
            let event = Self::record_loaded_model_locked(&mut state.snapshot, status);
            Ok((state.project(), event))
        };
        let (snapshot, event) = match owned {
            Some((owner, expected)) => {
                owner.with_running_session(&profile_id, expected, publish)??
            }
            None => publish()?,
        };
        self.publish_event(event);
        Ok(snapshot)
    }
}

impl ServingLoadOperation {
    /// For an adapter that ends its load when [`Self::stopped`] says so.
    pub fn can_be_stopped(&self) {
        let cursor = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let mut loads = state.pending.iter_mut();
            let Some(load) = loads.find(|load| load.token == self.token) else {
                return;
            };
            load.can_be_stopped = true;
            bump_snapshot_cursor(&mut state.snapshot);
            state.snapshot.cursor.clone()
        };
        let _ = self
            .updates
            .send(ServingStatusUpdateFeed::snapshot_required(cursor));
    }

    /// Until the owner stops the load, or its runtime profile.
    pub async fn stopped(&self) {
        // It also ends when nothing is known of the load any more.
        let _ = self.stop.clone().wait_for(|stop| *stop).await;
    }

    /// Finish an observed domain failure. Unknown means provider effects remain
    /// uncertain and must continue reserving the target until profile invalidation.
    pub fn finish_failure(&self, error: ModelServeError) {
        self.finish(Some(error));
    }

    fn finish(&self, error: Option<ModelServeError>) {
        let cursor = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(index) = state
                .pending
                .iter()
                .position(|load| load.token == self.token)
            else {
                return;
            };
            if !state.pending[index].valid {
                if error.is_none() {
                    state.pending.remove(index);
                }
                return;
            }
            if !state.pending[index].active {
                return;
            }
            let status = &state.pending[index].status;
            let error = error.unwrap_or_else(|| {
                ModelServeError::non_critical(
                    ModelServeErrorCode::Unknown,
                    "serving operation ended before its provider outcome was confirmed",
                )
                .for_model(status.model_id.clone())
                .for_profile(status.profile_id.clone())
                .for_provider(status.provider)
            });
            let load = &mut state.pending[index];
            load.active = false;
            load.status.load_state = ServedModelLoadState::Failed;
            load.status.last_error = Some(error.clone());
            state.snapshot.last_errors.push(error);
            bump_snapshot_cursor(&mut state.snapshot);
            state.snapshot.cursor.clone()
        };
        let _ = self
            .updates
            .send(ServingStatusUpdateFeed::snapshot_required(cursor));
    }
}

impl Drop for ServingLoadOperation {
    fn drop(&mut self) {
        self.finish(None);
    }
}

fn stale_operation() -> crate::PumasError {
    crate::PumasError::Config {
        message: "serving load admission is no longer current".into(),
    }
}

/// Whether the row keeps others from its model and name. A load that failed for
/// certain is over and holds nothing, so its model can be started again.
fn holds(row: &ServedModelStatus) -> bool {
    row.load_state != ServedModelLoadState::Failed
        || (row.last_error.as_ref()).is_none_or(|error| error.code == ModelServeErrorCode::Unknown)
}

fn same_target(left: &ServedModelStatus, right: &ServedModelStatus) -> bool {
    left.model_id == right.model_id
        && left.profile_id == right.profile_id
        && left.provider == right.provider
}

fn same_gateway_alias(left: &ServedModelStatus, right: &ServedModelStatus) -> bool {
    use super::gateway_alias::{gateway_alias_key, served_status_effective_gateway_alias};
    gateway_alias_key(served_status_effective_gateway_alias(left))
        == gateway_alias_key(served_status_effective_gateway_alias(right))
}

fn request_error(
    request: &ServeModelRequest,
    code: ModelServeErrorCode,
    message: &str,
) -> ModelServeError {
    ModelServeError::non_critical(code, message)
        .for_model(request.model_id.trim())
        .for_profile(request.config.profile_id.clone())
        .for_provider(request.config.provider)
}

fn pending_status(request: &ServeModelRequest) -> ServedModelStatus {
    ServedModelStatus {
        model_id: request.model_id.trim().into(),
        model_alias: Some(super::effective_gateway_model_alias(request)),
        provider: request.config.provider,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loading,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: request.config.gpu_layers,
        tensor_split: request.config.tensor_split.clone(),
        context_size: request.config.context_size,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: None,
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ModelServingConfig, RuntimeDeviceMode, RuntimeProviderId};
    use crate::providers::ProviderRegistry;

    fn request(model: &str, alias: &str) -> ServeModelRequest {
        ServeModelRequest {
            model_id: model.into(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: RuntimeProfileId::parse("router").unwrap(),
                device_mode: RuntimeDeviceMode::Cpu,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: Some(18000),
                parallel_requests: None,
                keep_loaded: true,
                model_alias: Some(alias.into()),
            },
        }
    }
    fn service() -> ServingService {
        ServingService::with_provider_registry(ProviderRegistry::builtin())
    }
    fn loaded(request: &ServeModelRequest) -> ServedModelStatus {
        let mut status = pending_status(request);
        status.load_state = ServedModelLoadState::Loaded;
        status
    }

    #[tokio::test]
    async fn an_unload_tells_what_it_waits_for_until_it_ends() {
        let service = service();
        let request = request("one", "one");
        let operation = service.begin_load(&request).unwrap();
        service
            .record_loaded_model_for_operation(&operation, loaded(&request), None)
            .unwrap();
        drop(operation);
        let unload = service.begin_unload("one", &request.config.profile_id);
        assert!(service.status().await.snapshot.unloads.is_empty());

        let mut updates = service.subscribe_updates();
        unload.tell(2, vec!["two".into()], false);
        assert!(updates.try_recv().unwrap().snapshot_required);
        let snapshot = service.status().await.snapshot;
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Unloading
        );
        let told = &snapshot.unloads[0];
        assert_eq!((told.model_id.as_str(), told.waits_for), ("one", 2));
        assert_eq!(told.also_stops, ["two"]);
        assert!(!told.forced);

        // The same again is no news.
        unload.tell(2, vec!["two".into()], false);
        assert!(updates.try_recv().is_err());
        unload.tell(1, Vec::new(), true);
        assert!(service.status().await.snapshot.unloads[0].forced);

        unload.failed("the runtime does not react", &["two".to_owned()]);
        let snapshot = service.status().await.snapshot;
        assert!(snapshot.unloads.is_empty());
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Loaded
        );
        // Whoever asked may not have waited for the answer. The model named then
        // has left the runtime since, and another came.
        let other = service.begin_load(&self::request("three", "three"));
        let failed = &service.status().await.snapshot.failed_unloads[0];
        assert_eq!(failed.reason, "the runtime does not react");
        assert_eq!(failed.force_also_stops, ["three"]);
        drop(other);

        let profile_id = &request.config.profile_id;
        let failures = async || service.status().await.snapshot.failed_unloads.len();
        drop(service.begin_unload("one", profile_id));
        assert_eq!(failures().await, 0);
        (service.begin_unload("one", profile_id)).failed("busy", &[]);
        assert_eq!(failures().await, 1);
        // Its runtime lets go of it after all, and loads it again by itself.
        service
            .record_unloaded_model("one", None, Some(profile_id), None)
            .await;
        service.record_loaded_model(loaded(&request)).await;
        assert_eq!(failures().await, 0);
    }

    #[tokio::test]
    async fn admission_reserves_identity_and_normalized_alias_and_only_counts_loaded() {
        let service = service();
        let request = request("one", "shared.alias");
        let mut updates = service.subscribe_updates();
        let operation = service.begin_load(&request).unwrap();
        assert!(updates.try_recv().unwrap().snapshot_required);
        let mut duplicate = request.clone();
        duplicate.config.model_alias = Some("other".into());
        assert!(service.begin_load(&duplicate).is_err());
        duplicate.model_id = "two".into();
        duplicate.config.model_alias = Some("shared_alias".into());
        assert_eq!(
            service.begin_load(&duplicate).unwrap_err().code,
            ModelServeErrorCode::DuplicateModelAlias
        );
        assert!(service.find_served_model("one", None, None).await.is_none());
        assert_eq!(service.status().await.snapshot.endpoint.model_count, 0);
        service
            .record_loaded_model_for_operation(&operation, loaded(&request), None)
            .unwrap();
        drop(operation);
        let snapshot = service.status().await.snapshot;
        assert_eq!(snapshot.served_models.len(), 1);
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Loaded
        );
        assert_eq!(snapshot.endpoint.model_count, 1);
        assert!(service.begin_load(&request).is_err());
    }

    #[tokio::test]
    async fn receipt_cannot_publish_an_alias_reserved_by_another_operation() {
        let service = service();
        let first = request("one", "first.alias");
        let second = request("two", "second.alias");
        let operation = service.begin_load(&first).unwrap();
        let other = service.begin_load(&second).unwrap();
        let before = service.status().await.snapshot;
        let mut forged = loaded(&first);
        forged.model_alias = second.config.model_alias.clone();
        assert!(service
            .record_loaded_model_for_operation(&operation, forged, None)
            .is_err());
        assert_eq!(service.status().await.snapshot, before);
        assert!(service.begin_load(&second).is_err());
        let mut normalized = loaded(&first);
        normalized.model_alias = Some("first_alias".into());
        service
            .record_loaded_model_for_operation(&operation, normalized, None)
            .unwrap();
        service
            .record_loaded_model_for_operation(&other, loaded(&second), None)
            .unwrap();
        assert_eq!(service.status().await.snapshot.endpoint.model_count, 2);
    }

    #[tokio::test]
    async fn cancellation_retains_uncertainty_until_profile_is_observed_unavailable() {
        let service = service();
        let request = request("one", "one");
        drop(service.begin_load(&request).unwrap());
        let snapshot = service.status().await.snapshot;
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Failed
        );
        assert_eq!(
            snapshot.served_models[0].last_error.as_ref().unwrap().code,
            ModelServeErrorCode::Unknown
        );
        assert!(service.begin_load(&request).is_err());
        assert_eq!(snapshot.endpoint.model_count, 0);
        service
            .record_profile_unavailable(&request.config.profile_id)
            .await
            .unwrap();
        assert!(service.status().await.snapshot.served_models.is_empty());
        assert!(service.begin_load(&request).is_ok());
    }

    #[tokio::test]
    async fn explicit_unknown_failure_retains_target_and_alias_reservations_after_drop() {
        let service = service();
        let first = request("one", "shared.alias");
        let operation = service.begin_load(&first).unwrap();
        operation.finish_failure(request_error(
            &first,
            ModelServeErrorCode::Unknown,
            "provider outcome is unknown",
        ));
        drop(operation);
        let snapshot = service.status().await.snapshot;
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Failed
        );
        assert_eq!(
            snapshot.served_models[0].last_error.as_ref().unwrap().code,
            ModelServeErrorCode::Unknown
        );
        assert!(service.begin_load(&first).is_err());
        let other = request("two", "shared_alias");
        assert_eq!(
            service.begin_load(&other).unwrap_err().code,
            ModelServeErrorCode::DuplicateModelAlias
        );
        service
            .record_profile_unavailable(&first.config.profile_id)
            .await
            .unwrap();
        assert!(service.status().await.snapshot.served_models.is_empty());
        assert!(service.begin_load(&other).is_ok());
    }

    #[tokio::test]
    async fn invalidated_active_receipt_excludes_overlap_and_cannot_publish_or_clear_successor() {
        let service = service();
        let request = request("one", "one");
        let old = service.begin_load(&request).unwrap();
        service
            .record_profile_unavailable(&request.config.profile_id)
            .await
            .unwrap();
        assert!(service.status().await.snapshot.served_models.is_empty());
        assert!(
            service.begin_load(&request).is_err(),
            "invisible active reservation must exclude overlap"
        );
        assert!(service
            .record_loaded_model_for_operation(&old, loaded(&request), None)
            .is_err());
        old.finish_failure(request_error(
            &request,
            ModelServeErrorCode::ProviderLoadFailed,
            "old failure",
        ));
        assert!(service.begin_load(&request).is_err());
        drop(old);
        let successor = service.begin_load(&request).unwrap();
        assert_eq!(
            service.status().await.snapshot.served_models[0].load_state,
            ServedModelLoadState::Loading
        );
        service
            .record_loaded_model_for_operation(&successor, loaded(&request), None)
            .unwrap();
        drop(successor);
        assert_eq!(
            service.status().await.snapshot.served_models[0].load_state,
            ServedModelLoadState::Loaded
        );
    }

    #[tokio::test]
    async fn known_failure_settles_only_its_target_and_allows_retry_without_alias_reservation() {
        let service = service();
        let first = request("one", "one");
        let second = request("two", "two");
        let old = service.begin_load(&first).unwrap();
        let other = service.begin_load(&second).unwrap();
        old.finish_failure(request_error(
            &first,
            ModelServeErrorCode::ProviderLoadFailed,
            "known failure",
        ));
        let snapshot = service.status().await.snapshot;
        assert_eq!(
            snapshot.served_models[0].load_state,
            ServedModelLoadState::Failed
        );
        assert_eq!(
            snapshot.served_models[1].load_state,
            ServedModelLoadState::Loading
        );
        let successor = service.begin_load(&first).unwrap();
        drop(old);
        assert_eq!(service.status().await.snapshot.served_models.len(), 2);
        service
            .record_loaded_model_for_operation(&successor, loaded(&first), None)
            .unwrap();
        drop(other);
        assert_eq!(service.status().await.snapshot.endpoint.model_count, 1);
    }

    #[tokio::test]
    async fn operation_receipt_never_bypasses_managed_process_generation() {
        let service = service();
        let request = request("one", "one");
        let operation = service.begin_load(&request).unwrap();
        let owner = crate::runtime_profiles::RuntimeProfileProcessOwner::default();
        let expected = crate::runtime_profiles::OwnedRuntimeProfileObservation {
            generation: 99,
            pid: Some(42),
            state: crate::models::RuntimeLifecycleState::Running,
            endpoint_url: crate::models::RuntimeEndpointUrl::parse("http://127.0.0.1:1").unwrap(),
            model_path: None,
            context_size: None,
        };
        assert!(service
            .record_loaded_model_for_operation(
                &operation,
                loaded(&request),
                Some((&owner, &expected))
            )
            .is_err());
        assert_eq!(
            service.status().await.snapshot.served_models[0].load_state,
            ServedModelLoadState::Loading
        );
        assert_eq!(service.status().await.snapshot.endpoint.model_count, 0);
    }

    #[tokio::test]
    async fn a_load_shows_since_when_it_runs_and_ends_when_it_is_stopped() {
        let service = ServingService::with_provider_registry(ProviderRegistry::builtin());
        let request = request("model", "alias");
        let profile = request.config.profile_id.clone();
        let operation = service.begin_load(&request).unwrap();
        let load = service.status().await.snapshot.loads.remove(0);
        assert_eq!((&*load.model_id, load.can_be_stopped), ("model", false));
        assert!(chrono::DateTime::parse_from_rfc3339(&load.started_at).is_ok());
        // One whose adapter does not listen is not waited for.
        assert!(!service.stop_load("model", None).await);

        operation.can_be_stopped();
        assert!(service.status().await.snapshot.loads[0].can_be_stopped);
        assert!(!service.stop_load("another", None).await);
        let follows = async move {
            operation.stopped().await;
            let reason = "it was stopped";
            let code = ModelServeErrorCode::ProviderLoadFailed;
            operation.finish_failure(ModelServeError::non_critical(code, reason));
        };
        let (stopped, ()) = tokio::join!(service.stop_load("model", Some(&profile)), follows);
        assert!(stopped);
        assert_eq!(service.status().await.snapshot.loads, []);

        // Stopping its profile ends it too.
        let operation = service.begin_load(&request).unwrap();
        service.state.lock().unwrap().invalidate_profile(&profile);
        operation.stopped().await;
    }
}
