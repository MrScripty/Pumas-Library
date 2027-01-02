//! Local runtime profile API methods.

use crate::models::{
    LaunchResponse, ModelRuntimeRoute, RuntimeEndpointUrl, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProfileMutationResponse, RuntimeProfileUpdateFeed, RuntimeProfileUpdateFeedResponse,
    RuntimeProfilesSnapshotResponse, RuntimeProviderId,
};
use crate::runtime_profiles::RuntimeProfileLaunchOverrides;
use crate::runtime_profiles::RuntimeProfileProcessOwner;
use crate::serving::ServingService;
use crate::{PumasApi, Result};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRuntimeShutdownSummary {
    pub profiles_processed: usize,
    pub processes_stopped: usize,
    pub errors: Vec<String>,
}

/// Cleans only the admitted process generation if a startup caller is dropped.
/// Disarm it once the caller intentionally keeps the healthy profile running.
pub struct OwnedRuntimeProfileCleanupTicket {
    owner: Arc<RuntimeProfileProcessOwner>,
    serving: Arc<ServingService>,
    profile_id: RuntimeProfileId,
    generation: u64,
    armed: bool,
}

impl OwnedRuntimeProfileCleanupTicket {
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedRuntimeProfileCleanupTicket {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let owner = self.owner.clone();
        let serving = self.serving.clone();
        let profile_id = self.profile_id.clone();
        let generation = self.generation;
        handle.spawn(async move {
            match owner
                .stop_if_generation_with_receipt(&profile_id, generation)
                .await
            {
                Ok(Some((receipt, Ok(_)))) => {
                    if let Err(error) = serving
                        .record_profile_unavailable_for_owned_generation(
                            &profile_id,
                            receipt.generation,
                            &owner,
                        )
                        .await
                    {
                        tracing::warn!(%error, "Owned trial cleanup could not update serving state");
                    }
                }
                Ok(Some((_, Err(error)))) | Err(error) => {
                    tracing::warn!(%error, "Owned trial cleanup failed");
                }
                Ok(None) => {}
            }
        });
    }
}

impl PumasApi {
    /// Return a cancellation guard for the exact owned profile generation.
    pub fn owned_runtime_profile_cleanup_ticket(
        &self,
        profile_id: RuntimeProfileId,
        generation: u64,
    ) -> OwnedRuntimeProfileCleanupTicket {
        let _ = self.primary();
        OwnedRuntimeProfileCleanupTicket {
            owner: self.primary().runtime_profile_service.process_owner.clone(),
            serving: self.primary().serving_service.clone(),
            profile_id,
            generation,
            armed: true,
        }
    }

    /// Reserve one model operation for an exact owned router generation.
    ///
    /// Busy or uncertain sessions reject immediately. Dropping an armed operation
    /// requires an explicit profile stop/restart before another model mutation,
    /// except for a load the router later tells the outcome of.
    pub fn begin_owned_router_model_operation(
        &self,
        profile_id: &RuntimeProfileId,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<crate::runtime_profiles::OwnedRouterModelOperation> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .process_owner
            .begin_router_model_operation(profile_id, expected)
    }

    /// The loads on a router that ended with an unknown outcome. Look them up
    /// before the router is asked, for [`Self::settle_router_load`]. `owned` is
    /// its process, when Pumas started it.
    pub fn unknown_router_loads(
        &self,
        profile_id: &RuntimeProfileId,
        owned: Option<&crate::runtime_profiles::OwnedRuntimeProfileObservation>,
    ) -> Result<crate::serving::UnknownRouterLoads> {
        self.try_primary()?;
        let primary = self.primary();
        let owner = &primary.runtime_profile_service.process_owner;
        let owned = owned.map(|owned| (&**owner, owned));
        primary
            .serving_service
            .unknown_router_loads(profile_id, owned)
    }

    /// Take a router back into use after a load with an unknown outcome, for one
    /// who has since asked this router what state `model_id` is in, and was told.
    pub fn settle_router_load(
        &self,
        profile_id: &RuntimeProfileId,
        owned: Option<&crate::runtime_profiles::OwnedRuntimeProfileObservation>,
        unknown: &crate::serving::UnknownRouterLoads,
        model_id: &str,
    ) -> Result<()> {
        self.try_primary()?;
        let primary = self.primary();
        let owner = &primary.runtime_profile_service.process_owner;
        let owned = owned.map(|owned| (&**owner, owned));
        let told = |model: &str| model == model_id;
        primary
            .serving_service
            .settle_unknown_router_loads(profile_id, owned, unknown, told)
    }

    /// Observe the retained process identity of a managed binary profile.
    pub fn observe_owned_runtime_profile(
        &self,
        profile_id: &RuntimeProfileId,
    ) -> Result<Option<crate::runtime_profiles::OwnedRuntimeProfileObservation>> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .process_owner
            .snapshot(profile_id)
    }

    /// The process that Pumas runs for a profile, noted by a request before it
    /// begins; `None` when there is none. `endpoint` is where the model is
    /// served, when it says so.
    pub fn owned_runtime_profile_launch(
        &self,
        profile_id: &RuntimeProfileId,
        endpoint: Option<&crate::models::RuntimeEndpointUrl>,
    ) -> Result<Option<crate::runtime_profiles::OwnedRuntimeLaunch>> {
        self.try_primary()?
            .runtime_profile_service
            .process_owner
            .current_launch(profile_id, endpoint)
    }

    /// What became of a launch, for a request that lost its connection to it:
    /// an engine that ended by itself says how.
    pub fn owned_runtime_launch_fate(
        &self,
        launch: &crate::runtime_profiles::OwnedRuntimeLaunch,
    ) -> Result<crate::runtime_profiles::OwnedRuntimeFate> {
        self.try_primary()?
            .runtime_profile_service
            .process_owner
            .fate(launch)
    }

    /// Prove that the current admitted child owns its configured loopback listener.
    pub fn owned_runtime_profile_has_listener(
        &self,
        profile_id: &RuntimeProfileId,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<bool> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .process_owner
            .owns_current_listener(profile_id, expected)
    }

    /// Bind transport cancellation to the exact current owned process session.
    /// The notification requests transport closure; it does not prove child or
    /// device cessation and gives the caller no process-stop authority.
    pub fn bind_owned_runtime_transport_stop(
        &self,
        profile_id: &RuntimeProfileId,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<tokio::sync::watch::Receiver<bool>> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .process_owner
            .bind_transport_stop(profile_id, expected)
    }

    pub async fn get_runtime_profiles_snapshot(&self) -> Result<RuntimeProfilesSnapshotResponse> {
        self.try_primary()?;
        self.primary().runtime_profile_service.snapshot().await
    }

    pub async fn list_runtime_profile_updates_since(
        &self,
        cursor: Option<&str>,
    ) -> Result<RuntimeProfileUpdateFeedResponse> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .list_updates_since(cursor)
            .await
    }

    pub fn subscribe_runtime_profile_updates(
        &self,
    ) -> tokio::sync::broadcast::Receiver<RuntimeProfileUpdateFeed> {
        let _ = self.primary();
        self.primary().runtime_profile_service.subscribe_updates()
    }

    pub async fn upsert_runtime_profile(
        &self,
        profile: RuntimeProfileConfig,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .upsert_profile(profile)
            .await
    }

    /// Gives each installed runtime one default profile the first time it is
    /// seen installed, on a device mode its installed builds support; see
    /// [`crate::runtime_profiles::RuntimeProfileService::seed_default_profiles`].
    pub async fn seed_default_runtime_profiles(
        &self,
        installed: &[crate::runtime_profiles::InstalledRuntime],
    ) -> Result<Vec<RuntimeProfileId>> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .seed_default_profiles(installed)
            .await
    }

    pub async fn delete_runtime_profile(
        &self,
        profile_id: RuntimeProfileId,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.try_primary()?;
        let primary = self.primary();
        let service = &primary.runtime_profile_service;
        let deleted = service.delete_profile(profile_id.clone()).await?;
        if deleted.success {
            // Nothing is left to say about what ran there.
            let serving = &primary.serving_service;
            serving.record_profile_unavailable(&profile_id).await;
        }
        Ok(deleted)
    }

    pub async fn set_model_runtime_route(
        &self,
        route: ModelRuntimeRoute,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .set_model_route(route)
            .await
    }

    pub async fn clear_model_runtime_route(
        &self,
        provider: RuntimeProviderId,
        model_id: String,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .clear_model_route(provider, model_id)
            .await
    }

    pub async fn resolve_runtime_profile_endpoint(
        &self,
        provider: RuntimeProviderId,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .resolve_profile_endpoint(provider, profile_id)
            .await
    }

    pub async fn resolve_runtime_profile_endpoint_for_operation(
        &self,
        provider: RuntimeProviderId,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .resolve_profile_endpoint_for_operation(provider, profile_id)
            .await
    }

    pub async fn resolve_model_runtime_profile_endpoint(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .resolve_model_endpoint(provider, model_id, profile_id)
            .await
    }

    pub async fn resolve_model_runtime_profile_endpoint_for_operation(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .resolve_model_endpoint_for_operation(provider, model_id, profile_id)
            .await
    }

    pub async fn model_runtime_route_auto_load(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
    ) -> Result<Option<bool>> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .model_route_auto_load(provider, model_id)
            .await
    }

    /// The name clients call `model_id` by on `profile_id`, when its route
    /// sets one.
    pub async fn model_runtime_route_alias(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        profile_id: &RuntimeProfileId,
    ) -> Result<Option<String>> {
        self.try_primary()?;
        self.primary()
            .runtime_profile_service
            .model_route_alias(provider, model_id, profile_id)
            .await
    }

    pub async fn launch_runtime_profile(
        &self,
        profile_id: RuntimeProfileId,
        tag: &str,
        version_dir: &Path,
    ) -> Result<LaunchResponse> {
        self.try_primary()?;
        self.launch_runtime_profile_for_model(profile_id, tag, version_dir, None)
            .await
    }

    pub async fn launch_runtime_profile_for_model(
        &self,
        profile_id: RuntimeProfileId,
        tag: &str,
        version_dir: &Path,
        model_id: Option<&str>,
    ) -> Result<LaunchResponse> {
        self.try_primary()?;
        self.launch_runtime_profile_for_model_with_overrides(
            profile_id,
            tag,
            version_dir,
            model_id,
            None,
        )
        .await
    }

    pub async fn launch_runtime_profile_for_model_with_overrides(
        &self,
        profile_id: RuntimeProfileId,
        tag: &str,
        version_dir: &Path,
        model_id: Option<&str>,
        overrides: Option<RuntimeProfileLaunchOverrides>,
    ) -> Result<LaunchResponse> {
        self.try_primary()?;
        super::state_runtime_profiles::launch_runtime_profile(
            self.primary(),
            profile_id,
            tag,
            version_dir,
            model_id.map(ToOwned::to_owned),
            overrides,
        )
        .await
    }

    /// Prepare `model_id` for Strata with the installed version at
    /// `version_dir`, ahead of its launch on `profile_id`: the scan and setup
    /// can take minutes, so they run without the runtime's lifecycle lease,
    /// and the launch reuses what they prepared, on the profile's own
    /// device, as the launch does. `context_size` is the context the request asks
    /// for, which setup plans memory for. `record` keeps the version from
    /// being removed meanwhile: take it under the lifecycle lease. Keep the
    /// returned hold until the launch has returned: no other serve prepares
    /// the model's folder again in between, and the launch reuses it without
    /// waiting.
    pub async fn prepare_strata_model(
        &self,
        version_dir: &Path,
        record: std::sync::Arc<crate::strata_distribution::PreparationRecord>,
        profile_id: RuntimeProfileId,
        model_id: &str,
        context_size: Option<u32>,
    ) -> Result<Option<crate::strata_distribution::PreparedReservation>> {
        self.try_primary()?;
        let primary = self.primary();
        // A profile that still runs a process would refuse the launch after
        // the preparation, which could rewrite files its server reads.
        primary
            .runtime_profile_service
            .process_owner
            .ensure_inactive(&profile_id)?;
        let spec = primary
            .runtime_profile_service
            .managed_profile_launch_spec(profile_id)
            .await?;
        let device = crate::strata_distribution::launch_device(&spec.device);
        let (source, home) =
            super::state_runtime_profiles::strata_model_source(primary, model_id).await?;
        let plan = crate::strata_distribution::Plan {
            device: device.as_deref(),
            context: context_size,
        };
        crate::strata_distribution::prepare_model(
            version_dir,
            source,
            &home,
            plan,
            crate::strata_distribution::Preparation::Prepare(record),
        )
        .await
        .map(|prepared| prepared.reservation)
    }

    /// Launch and return the immutable identity admitted by this exact call.
    pub async fn launch_runtime_profile_for_model_with_receipt(
        &self,
        profile_id: RuntimeProfileId,
        tag: &str,
        version_dir: &Path,
        model_id: Option<&str>,
        overrides: Option<RuntimeProfileLaunchOverrides>,
    ) -> Result<crate::runtime_profiles::OwnedRuntimeProfileLaunchReceipt> {
        self.try_primary()?;
        super::state_runtime_profiles::launch_runtime_profile_with_receipt(
            self.primary(),
            profile_id,
            tag,
            version_dir,
            model_id.map(ToOwned::to_owned),
            overrides,
            None,
        )
        .await
    }

    /// Launch like [`Self::launch_runtime_profile_for_model_with_receipt`],
    /// with the slots the run sets for a runtime that takes them per run (a
    /// dedicated llama.cpp process); `None` lets the preset or Pumas choose.
    pub async fn launch_runtime_profile_for_model_with_slots(
        &self,
        profile_id: RuntimeProfileId,
        tag: &str,
        version_dir: &Path,
        model_id: Option<&str>,
        overrides: Option<RuntimeProfileLaunchOverrides>,
        parallel_requests: Option<u32>,
    ) -> Result<crate::runtime_profiles::OwnedRuntimeProfileLaunchReceipt> {
        self.try_primary()?;
        super::state_runtime_profiles::launch_runtime_profile_with_receipt(
            self.primary(),
            profile_id,
            tag,
            version_dir,
            model_id.map(ToOwned::to_owned),
            overrides,
            parallel_requests,
        )
        .await
    }

    pub async fn stop_runtime_profile(&self, profile_id: RuntimeProfileId) -> Result<bool> {
        self.try_primary()?;
        super::state_runtime_profiles::stop_runtime_profile(self.primary(), profile_id).await
    }

    /// Stop an owned runtime only if the profile still belongs to the specified
    /// launch generation. A successor process is left running.
    pub async fn stop_runtime_profile_if_generation(
        &self,
        profile_id: RuntimeProfileId,
        generation: u64,
    ) -> Result<bool> {
        self.try_primary()?;
        super::state_runtime_profiles::stop_runtime_profile_if_generation(
            self.primary(),
            profile_id,
            generation,
        )
        .await
    }

    /// Stop a dedicated-model profile only while its owned process is the one
    /// launched for `model_id`. The process owner compares the launch model
    /// file with the model's primary file and requests the stop under one
    /// lock, so a successor launched for another model is left running.
    /// Returns `false` when no owned process serves the model.
    pub async fn stop_runtime_profile_serving_model(
        &self,
        profile_id: RuntimeProfileId,
        model_id: &str,
    ) -> Result<bool> {
        self.try_primary()?;
        let primary = self.primary();
        let Some(model_file) = primary.model_library.get_primary_model_file(model_id) else {
            return Ok(false);
        };
        super::state_runtime_profiles::stop_runtime_profile_if_model(
            primary,
            profile_id,
            &model_file,
        )
        .await
    }

    pub async fn stop_all_managed_runtime_profiles(&self) -> Result<ManagedRuntimeShutdownSummary> {
        self.try_primary()?;
        super::state_runtime_profiles::stop_all_managed_runtime_profiles(self.primary()).await
    }
}
