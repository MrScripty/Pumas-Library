//! Generation-fenced router projections; observation never settles a load receipt.
use super::operation::UnknownLoad;
use super::{bump_snapshot_cursor, ServingService};
use crate::models::{RouterCatalogState, RouterObservationState, RouterProfileSyncStatus};
use crate::models::{
    RuntimeProfileId, ServedModelLoadState, ServingEndpointMode, ServingEndpointStatus,
    ServingStatusSnapshot,
};
use crate::models::{ServedModelStatus, ServingStatusUpdateFeed};
use crate::runtime_profiles::{
    OwnedRuntimeProfileObservation, RuntimeProfileProcessOwner, UnsettledRouterLoad,
};

/// The loads on a router whose outcome nobody knew at one moment. Only what the
/// router is asked after that can tell it: an earlier answer may be from before
/// the load, however late it arrives.
#[derive(Debug)]
pub struct UnknownRouterLoads {
    unsettled: Option<UnsettledRouterLoad>,
    loads: Vec<UnknownLoad>,
}

impl UnknownRouterLoads {
    /// Take the router back into use when `told` covers what is uncertain about
    /// it. Whether that ended it.
    pub(crate) fn settle_owned_router(
        &self,
        owner: &RuntimeProfileProcessOwner,
        profile_id: &RuntimeProfileId,
        receipt: &OwnedRuntimeProfileObservation,
        told: impl Fn(&str) -> bool,
    ) -> crate::Result<bool> {
        match &self.unsettled {
            Some(load) if told(&load.model_id) => {
                owner.settle_router_load(profile_id, receipt, load)
            }
            _ => Ok(false),
        }
    }
}

impl ServingService {
    pub(crate) fn publish_router_observation(
        &self,
        profile_id: &RuntimeProfileId,
        receipt: &OwnedRuntimeProfileObservation,
        owner: &RuntimeProfileProcessOwner,
        sampled_cursor: &str,
        rows: Vec<ServedModelStatus>,
        sync: RouterProfileSyncStatus,
    ) -> crate::Result<bool> {
        if sync.profile_id != *profile_id || sync.generation != receipt.generation {
            return Ok(false);
        }
        let result = owner.with_running_session(profile_id, receipt, || {
            let mut state = self.state.lock().expect("serving state poisoned");
            if state.snapshot.cursor != sampled_cursor {
                return None;
            }
            let before = state.snapshot.clone();
            let mut merged = state
                .snapshot
                .served_models
                .iter()
                .filter(|row| row.profile_id != *profile_id || state.reserves_target(row))
                .cloned()
                .collect::<Vec<_>>();
            for mut row in rows {
                if row.profile_id != *profile_id || state.reserves_target(&row) {
                    continue;
                }
                let existing = before.served_models.iter().find(|existing| {
                    existing.profile_id == row.profile_id
                        && existing.model_id == row.model_id
                        && existing.provider == row.provider
                });
                let its_own = row.model_alias.clone();
                if let Some(existing) = existing {
                    row.model_alias = existing.model_alias.clone();
                    row.device_mode = existing.device_mode;
                    row.device_id = existing.device_id.clone();
                    row.gpu_layers = existing.gpu_layers;
                    row.tensor_split = existing.tensor_split.clone();
                    row.context_size = existing.context_size;
                    row.keep_loaded = existing.keep_loaded;
                    row.loaded_at = existing.loaded_at.clone();
                } else if let Some(start) = state.former_start(&row) {
                    // That start ended without its model being published. Its
                    // name still holds; how the model runs, the router says.
                    row.model_alias = start.model_alias.clone();
                }
                // While it was not loaded, another model can have got its name.
                if state.name_is_anothers(&row) {
                    row.model_alias = its_own;
                }
                state.retire_settled_failure(&row);
                merged.push(row);
            }
            state.snapshot.served_models = merged;
            state.forget_failed_unloads_of_gone();
            set_sync(&mut state.snapshot, sync);
            refresh_endpoint(&mut state.snapshot);
            Some(changed_feed(&mut state.snapshot, &before))
        })?;
        match result {
            None => Ok(false),
            Some(feed) => {
                if let Some(feed) = feed {
                    self.publish_feed(feed);
                }
                Ok(true)
            }
        }
    }

    /// Look this up before the router is asked for its models, for
    /// [`Self::settle_unknown_router_loads`]. `owned` is the router's process,
    /// when Pumas started it.
    pub(crate) fn unknown_router_loads(
        &self,
        profile_id: &RuntimeProfileId,
        owned: Option<(&RuntimeProfileProcessOwner, &OwnedRuntimeProfileObservation)>,
    ) -> crate::Result<UnknownRouterLoads> {
        let unsettled = match owned {
            Some((owner, receipt)) => owner.unsettled_router_load(profile_id, receipt)?,
            None => None,
        };
        let state = self.state.lock().expect("serving state poisoned");
        Ok(UnknownRouterLoads {
            unsettled,
            loads: state.unknown_loads(profile_id),
        })
    }

    /// The router was asked after `unknown` was looked up, and `told` says of
    /// which models its answer tells what became of their loads.
    pub(crate) fn settle_unknown_router_loads(
        &self,
        profile_id: &RuntimeProfileId,
        owned: Option<(&RuntimeProfileProcessOwner, &OwnedRuntimeProfileObservation)>,
        unknown: &UnknownRouterLoads,
        told: impl Fn(&str) -> bool,
    ) -> crate::Result<()> {
        let all_settled = match owned {
            Some((owner, receipt)) => {
                unknown.settle_owned_router(owner, profile_id, receipt, &told)?
            }
            None => true,
        };
        self.settle_unknown_loads(profile_id, unknown, told, all_settled);
        Ok(())
    }

    /// The second half of [`Self::settle_unknown_router_loads`].
    pub(crate) fn settle_unknown_loads(
        &self,
        profile_id: &RuntimeProfileId,
        unknown: &UnknownRouterLoads,
        told: impl Fn(&str) -> bool,
        all_settled: bool,
    ) {
        let loads = unknown.loads.iter().filter(|load| told(&load.model_id));
        self.publish_settled_loads(profile_id, loads, all_settled);
    }

    /// `all_settled`: nothing else about the router is uncertain.
    fn publish_settled_loads<'a>(
        &self,
        profile_id: &RuntimeProfileId,
        loads: impl Iterator<Item = &'a UnknownLoad>,
        all_settled: bool,
    ) {
        let cursor = {
            let mut state = self.state.lock().expect("serving state poisoned");
            let mut changed = false;
            for load in loads {
                changed |= state.settle_unknown_load(load);
            }
            let profiles = &mut state.snapshot.router_profiles;
            let sync = profiles.iter_mut().find(|sync| {
                sync.profile_id == *profile_id
                    && sync.catalog_state == RouterCatalogState::Uncertain
            });
            if let Some(sync) = sync.filter(|_| all_settled) {
                // What it holds is observed next.
                sync.catalog_state = RouterCatalogState::Current;
                changed = true;
            }
            if !changed {
                return;
            }
            bump_snapshot_cursor(&mut state.snapshot);
            state.snapshot.cursor.clone()
        };
        self.publish_feed(ServingStatusUpdateFeed::snapshot_required(cursor));
    }

    pub(crate) fn publish_router_sync(
        &self,
        receipt: &OwnedRuntimeProfileObservation,
        owner: &RuntimeProfileProcessOwner,
        sync: RouterProfileSyncStatus,
    ) -> crate::Result<()> {
        if sync.generation != receipt.generation {
            return Ok(());
        }
        let profile_id = sync.profile_id.clone();
        let feed = owner
            .with_current_generation(&profile_id, receipt.generation, || {
                let mut state = self.state.lock().expect("serving state poisoned");
                let before = state.snapshot.clone();
                set_sync(&mut state.snapshot, sync);
                refresh_endpoint(&mut state.snapshot);
                changed_feed(&mut state.snapshot, &before)
            })?
            .flatten();
        if let Some(feed) = feed {
            self.publish_feed(feed);
        }
        Ok(())
    }
}

#[cfg(feature = "test-support")]
impl ServingService {
    /// [`Self::publish_router_sync`] without an owned router session.
    pub(crate) fn record_router_sync_for_test(&self, sync: RouterProfileSyncStatus) {
        let feed = {
            let mut state = self.state.lock().expect("serving state poisoned");
            let before = state.snapshot.clone();
            set_sync(&mut state.snapshot, sync);
            refresh_endpoint(&mut state.snapshot);
            changed_feed(&mut state.snapshot, &before)
        };
        if let Some(feed) = feed {
            self.publish_feed(feed);
        }
    }
}

fn set_sync(snapshot: &mut ServingStatusSnapshot, mut sync: RouterProfileSyncStatus) {
    if sync.catalog_state == crate::models::RouterCatalogState::Uncertain {
        sync.observation_state = RouterObservationState::Unavailable;
    }
    if let Some(existing) = snapshot
        .router_profiles
        .iter_mut()
        .find(|row| row.profile_id == sync.profile_id)
    {
        *existing = sync;
    } else {
        snapshot.router_profiles.push(sync);
    }
}

fn changed_feed(
    snapshot: &mut ServingStatusSnapshot,
    before: &ServingStatusSnapshot,
) -> Option<ServingStatusUpdateFeed> {
    if snapshot == before {
        return None;
    }
    bump_snapshot_cursor(snapshot);
    Some(ServingStatusUpdateFeed {
        cursor: snapshot.cursor.clone(),
        events: Vec::new(),
        stale_cursor: false,
        snapshot_required: true,
    })
}

pub(super) fn profile_is_current(
    snapshot: &ServingStatusSnapshot,
    profile_id: &RuntimeProfileId,
) -> bool {
    snapshot
        .router_profiles
        .iter()
        .find(|sync| &sync.profile_id == profile_id)
        .is_none_or(|sync| sync.is_observation_current())
}

pub(super) fn refresh_endpoint(snapshot: &mut ServingStatusSnapshot) {
    let count = snapshot
        .served_models
        .iter()
        .filter(|row| {
            row.load_state == ServedModelLoadState::Loaded
                && profile_is_current(snapshot, &row.profile_id)
        })
        .count() as u32;
    snapshot.endpoint = if count == 0 {
        ServingEndpointStatus::not_configured()
    } else {
        ServingEndpointStatus {
            endpoint_mode: ServingEndpointMode::PumasGateway,
            endpoint_url: None,
            model_count: count,
            message: Some("Use the Pumas /v1 serving gateway for loaded models".to_string()),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RouterCatalogState;

    #[test]
    fn uncertain_catalog_is_never_current_and_normalizes_on_publication() {
        let sync = RouterProfileSyncStatus {
            profile_id: RuntimeProfileId::parse("synthetic-router").unwrap(),
            generation: 1,
            observation_state: RouterObservationState::Current,
            catalog_state: RouterCatalogState::Uncertain,
            pending_model_ids: Vec::new(),
            last_error: None,
        };
        assert!(!sync.is_observation_current());
        let mut snapshot = ServingStatusSnapshot::empty();
        snapshot.router_profiles.push(sync.clone());
        assert!(!profile_is_current(&snapshot, &sync.profile_id));
        set_sync(&mut snapshot, sync);
        assert_eq!(
            snapshot.router_profiles[0].observation_state,
            RouterObservationState::Unavailable
        );
        snapshot.router_profiles[0].catalog_state = RouterCatalogState::Pending;
        snapshot.router_profiles[0].observation_state = RouterObservationState::Current;
        assert!(snapshot.router_profiles[0].is_observation_current());
    }

    /// Whoever hears from the router first is served at once. Waiting for the
    /// observer to look again would refuse the request that asked.
    #[test]
    fn a_router_that_told_is_no_longer_uncertain() {
        let serving =
            ServingService::with_provider_registry(crate::providers::ProviderRegistry::builtin());
        let profile = RuntimeProfileId::parse("router").unwrap();
        let sync = RouterProfileSyncStatus {
            profile_id: profile.clone(),
            generation: 1,
            observation_state: RouterObservationState::Unavailable,
            catalog_state: RouterCatalogState::Uncertain,
            pending_model_ids: Vec::new(),
            last_error: None,
        };
        set_sync(&mut serving.state.lock().unwrap().snapshot, sync);
        let state = || {
            let state = serving.state.lock().unwrap();
            state.snapshot.router_profiles[0].catalog_state
        };
        // Something else about it is uncertain too.
        serving.publish_settled_loads(&profile, [].iter(), false);
        assert_eq!(state(), RouterCatalogState::Uncertain);
        serving.publish_settled_loads(&profile, [].iter(), true);
        assert_eq!(state(), RouterCatalogState::Current);
    }

    /// Also of a router that Pumas does not run: what it was asked before a load
    /// ended says nothing about it.
    #[tokio::test]
    async fn an_answer_settles_only_the_loads_unknown_when_it_was_asked_for() {
        let serving =
            ServingService::with_provider_registry(crate::providers::ProviderRegistry::builtin());
        let profile = RuntimeProfileId::parse("router").unwrap();
        let request = crate::models::ServeModelRequest {
            model_id: "a".into(),
            config: serde_json::from_value(serde_json::json!({
                "provider": "llama_cpp", "profile_id": "router", "device_mode": "cpu",
                "keep_loaded": true,
            }))
            .unwrap(),
        };
        let load = serving.begin_load(&request).unwrap();
        let early = serving.unknown_router_loads(&profile, None).unwrap();
        drop(load);
        let settle = |unknown| {
            serving
                .settle_unknown_router_loads(&profile, None, unknown, |model| model == "a")
                .unwrap();
        };
        settle(&early);
        assert!(serving.begin_load(&request).is_err());
        settle(&serving.unknown_router_loads(&profile, None).unwrap());
        assert!(serving.begin_load(&request).is_ok());
    }
}
