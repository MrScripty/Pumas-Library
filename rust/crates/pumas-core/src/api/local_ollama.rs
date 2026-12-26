//! What an install that used local Ollama is told and offered after the
//! upgrade that removed it (see [`crate::local_ollama`]).

use crate::local_ollama::{
    self, LocalOllamaRemoval, OllamaProposalState, OllamaServingProposal, RemovalState,
    RetiredOllamaProfile, REMOVED_REASON,
};
use crate::models::{
    ModelRuntimeRoute, RuntimeProfileMutationResponse, RuntimeProfilesSnapshot, RuntimeProviderId,
};
use crate::runtime_profiles::{ollama_profile_of, propose_llama_cpp_profile};
use crate::serving::derive_model_alias;
use crate::{PumasApi, PumasError, Result};

const NEEDS_LLAMA_CPP: &str = "llama.cpp is not installed. Install it to run this model.";

impl PumasApi {
    /// The removal of local Ollama as it concerns this install: whether it
    /// was used, the old profiles, a llama.cpp proposal per model served
    /// through it, and the files it left with their sizes. Reads only.
    pub async fn local_ollama_removal(
        &self,
        llama_cpp_installed: bool,
    ) -> Result<LocalOllamaRemoval> {
        self.try_primary()?;
        let snapshot = self.get_runtime_profiles_snapshot().await?.snapshot;
        let launcher_root = self.launcher_root().to_path_buf();
        let (state, installed_versions, model_store) = tokio::task::spawn_blocking(move || {
            Ok::<_, PumasError>((
                RemovalState::load(&launcher_root)?,
                local_ollama::installed_versions(&launcher_root),
                local_ollama::model_store(local_ollama::this_model_store_path()),
            ))
        })
        .await
        .map_err(|error| PumasError::Other(format!("Reading Ollama's files stopped: {error}")))??;

        let mut proposals = Vec::new();
        for route in ollama_routes(&snapshot) {
            proposals.push(
                self.ollama_proposal(&snapshot, route, llama_cpp_installed)
                    .await?,
            );
        }
        let profiles: Vec<_> = snapshot
            .profiles
            .iter()
            .filter(|profile| profile.provider == RuntimeProviderId::Ollama)
            .collect();
        let was_used = installed_versions.is_some()
            || !proposals.is_empty()
            || profiles
                .iter()
                .any(|profile| !local_ollama::is_untouched_seed(profile));
        Ok(LocalOllamaRemoval {
            was_used,
            acknowledged: state.acknowledged,
            reason: REMOVED_REASON.to_string(),
            profiles: profiles
                .into_iter()
                .map(|profile| RetiredOllamaProfile {
                    profile_id: profile.profile_id.clone(),
                    name: profile.name.clone(),
                    management_mode: profile.management_mode,
                    endpoint_url: profile.endpoint_url.clone(),
                })
                .collect(),
            proposals,
            installed_versions,
            model_store,
            processes: state.processes,
        })
    }

    /// Moves `model_id` to the llama.cpp preset proposed for it. Refused with
    /// the reason when llama.cpp cannot run the model.
    pub async fn accept_local_ollama_proposal(
        &self,
        model_id: &str,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.try_primary()?;
        let snapshot = self.get_runtime_profiles_snapshot().await?.snapshot;
        let Some(route) = ollama_routes(&snapshot).find(|route| route.model_id == model_id) else {
            return Err(PumasError::InvalidParams {
                message: format!("{model_id} was not served through local Ollama"),
            });
        };
        // A preset may be made before llama.cpp is installed.
        let proposal = self.ollama_proposal(&snapshot, route, true).await?;
        if proposal.state == OllamaProposalState::Unavailable {
            return Err(PumasError::InvalidParams {
                message: proposal
                    .reason
                    .unwrap_or_else(|| "llama.cpp cannot run this model".to_string()),
            });
        }
        self.primary()
            .runtime_profile_service
            .accept_ollama_proposal(proposal.model_id, proposal.model_alias)
            .await
    }

    /// Records that the person has read the removal notice.
    pub async fn acknowledge_local_ollama_removal(&self) -> Result<()> {
        self.try_primary()?;
        let launcher_root = self.launcher_root().to_path_buf();
        self.change_ollama_files("save the local Ollama notice", move || {
            local_ollama::acknowledge(&launcher_root)
        })
        .await
    }

    /// Removes the Ollama versions Pumas installed, because the person asked,
    /// and returns the bytes freed. Ollama's own models are never removed.
    pub async fn remove_local_ollama_versions(&self) -> Result<u64> {
        self.try_primary()?;
        let launcher_root = self.launcher_root().to_path_buf();
        self.change_ollama_files("remove the installed Ollama versions", move || {
            local_ollama::remove_installed_versions(
                &launcher_root,
                local_ollama::this_model_store_path().as_deref(),
            )
        })
        .await
    }

    /// Runs `work` as an operation this library owns: when the caller goes
    /// away, shutdown still waits for it before the library is released.
    async fn change_ollama_files<T: Send + 'static>(
        &self,
        operation: &'static str,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.primary()
            .runtime_tasks
            .run_owned(operation, move |context| async move {
                // A refusal is the caller's answer, not a failure of the owner,
                // which would fail the next shutdown.
                context.run_blocking(operation, work).await
            })
            .await?
    }

    async fn ollama_proposal(
        &self,
        snapshot: &RuntimeProfilesSnapshot,
        route: &ModelRuntimeRoute,
        llama_cpp_installed: bool,
    ) -> Result<OllamaServingProposal> {
        let model_id = route.model_id.clone();
        let from = ollama_profile_of(&snapshot.profiles, route);
        let last_segment = model_id.rsplit('/').next().unwrap_or(&model_id).to_string();
        let model = self.get_model(&model_id).await?;
        // The name v0.9.0 registered the model under in Ollama.
        let old_alias = derive_model_alias(
            model
                .as_ref()
                .map_or(last_segment.as_str(), |model| model.cleaned_name.as_str()),
        );
        let model_alias = proposed_alias(&snapshot.routes, &model_id, old_alias);
        let unavailable = |model_name: String, reason: String, runnable_engines: Vec<String>| {
            OllamaServingProposal {
                model_id: model_id.clone(),
                model_name,
                ollama_profile_id: from.map(|profile| profile.profile_id.clone()),
                model_alias: model_alias.clone(),
                state: OllamaProposalState::Unavailable,
                reason: Some(reason),
                llama_cpp_profile: None,
                creates_profile: false,
                runnable_engines,
            }
        };
        let Some(model) = model else {
            return Ok(unavailable(
                last_segment,
                "This model is not in the library now.".to_string(),
                Vec::new(),
            ));
        };

        let registry = self.primary().serving_service.provider_registry();
        let options = self.get_model_run_options(&model_id).await?;
        let runnable_engines = options
            .providers
            .iter()
            .filter(|option| option.runnable)
            .filter_map(|option| registry.get(option.provider))
            .map(|behavior| behavior.display_name.to_string())
            .collect();
        let llama_cpp = options
            .providers
            .iter()
            .find(|option| option.provider == RuntimeProviderId::LlamaCpp);
        let Some(behavior) = registry
            .get(RuntimeProviderId::LlamaCpp)
            .filter(|_| llama_cpp.is_some_and(|option| option.runnable))
        else {
            let reason = llama_cpp
                .and_then(|option| option.refusal.as_ref())
                .map_or("llama.cpp is not available in this Pumas", |refusal| {
                    refusal.message.as_str()
                });
            return Ok(unavailable(
                model.official_name,
                reason.to_string(),
                runnable_engines,
            ));
        };
        let proposed = propose_llama_cpp_profile(
            &snapshot.profiles,
            &snapshot.routes,
            behavior,
            &model_id,
            from,
        );
        let (state, reason) = if llama_cpp_installed {
            (OllamaProposalState::Ready, None)
        } else {
            (
                OllamaProposalState::NeedsLlamaCpp,
                Some(NEEDS_LLAMA_CPP.to_string()),
            )
        };
        Ok(OllamaServingProposal {
            model_name: model.official_name,
            ollama_profile_id: from.map(|profile| profile.profile_id.clone()),
            model_alias,
            state,
            reason,
            llama_cpp_profile: Some(proposed.profile),
            creates_profile: proposed.creates,
            runnable_engines,
            model_id,
        })
    }
}

/// The name clients will use for the model on llama.cpp. A model that already
/// has a llama.cpp route keeps the name it has there, which is its library id
/// when the route names none. Any other model keeps the name Ollama used, or
/// gets its library id when another model's llama.cpp route has that name.
fn proposed_alias(routes: &[ModelRuntimeRoute], model_id: &str, old_alias: String) -> String {
    let mut llama_cpp = routes
        .iter()
        .filter(|route| route.provider == RuntimeProviderId::LlamaCpp);
    let own = llama_cpp
        .clone()
        .find(|route| route.model_id == model_id)
        .map(|route| route.model_alias.clone());
    let taken = llama_cpp.any(|route| {
        route.model_id != model_id && route.model_alias.as_deref() == Some(old_alias.as_str())
    });
    match own {
        Some(alias) => alias.unwrap_or_else(|| model_id.to_string()),
        None if taken || old_alias.is_empty() => model_id.to_string(),
        None => old_alias,
    }
}

fn ollama_routes(snapshot: &RuntimeProfilesSnapshot) -> impl Iterator<Item = &ModelRuntimeRoute> {
    snapshot
        .routes
        .iter()
        .filter(|route| route.provider == RuntimeProviderId::Ollama)
}
