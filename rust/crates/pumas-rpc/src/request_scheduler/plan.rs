//! Which library model a request means that no served model has the name of,
//! and how to load it. Every refusal here comes before anything is loaded.

use super::driver::SILENT_AFTER;
use super::reads::Of;
use super::settings::{Run, Runs, Settings};
use super::{told, RequestScheduler, ScheduleRefusal, NO_ANSWER};
use crate::access::{capability_names, Caller};
use crate::contract::model_operations::{Capability, ErrorCode};
use crate::server::AppState;
use pumas_library::access::{AccessPolicy, OperationName, Principal};
use pumas_library::models::{
    ModelServeErrorCode, ModelServingConfig, RuntimeProfileId, RuntimeProfilesSnapshot,
    RuntimeProviderId, RuntimeProviderMode, ServeModelRequest, ServedModelLoadState,
    ServedModelStatus,
};
use pumas_library::serving::ProfileChoice;
use pumas_library::{
    OpenAiGatewayEndpoint, ProviderRegistry, ProviderUnloadBehavior, PumasApi, ServingTask,
};
use pumas_scheduler::{LoadPlan, Needs, ServingKey};
use std::sync::Arc;

/// What a request asks for.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub(crate) caller: &'a Caller,
    /// The names of the operation; empty for any.
    pub(crate) operation: &'a [OperationName],
    pub(crate) model: &'a str,
    pub(crate) profile: Option<&'a str>,
    /// The OpenAI endpoint it came to, when the operation has one.
    pub(crate) endpoint: Option<OpenAiGatewayEndpoint>,
}

/// What the scheduler can do for a request.
pub(super) struct Plan {
    pub(super) planned: Planned,
    /// The model it means is loaded, and being unloaded this moment. It may stay
    /// after all.
    pub(super) going: Option<ServingKey>,
}

pub(super) enum Planned {
    /// Nothing the scheduler could load has this name, or the caller may not
    /// know that something has: the answer is the same as without it.
    NotOurs,
    /// It is served by now.
    Served,
    Refused(ScheduleRefusal),
    Load(Box<Load>),
}

/// Whether a serving fills its runtime profile.
pub(super) fn takes_whole_profile(
    registry: &ProviderRegistry,
    profiles: &RuntimeProfilesSnapshot,
    provider: RuntimeProviderId,
    profile: &RuntimeProfileId,
) -> bool {
    match registry
        .get(provider)
        .map(|behavior| behavior.unload_behavior)
    {
        Some(ProviderUnloadBehavior::DedicatedProcess) => true,
        // llama.cpp runs a router, or one process for one model.
        Some(ProviderUnloadBehavior::RouterPreset) => profiles.profiles.iter().any(|candidate| {
            candidate.profile_id == *profile
                && candidate.provider_mode == RuntimeProviderMode::LlamaCppDedicated
        }),
        _ => false,
    }
}

/// How the scheduler would get the model loaded.
pub(super) struct Load {
    /// What it would take.
    pub(super) plan: LoadPlan,
    pub(super) start: ServeModelRequest,
    /// Somebody else is at it already.
    pub(super) joins: bool,
    /// Nobody knows what became of its last load.
    pub(super) unknown: bool,
    /// Pumas chose the runtime profile, so it can choose another.
    pub(super) profile_is_free: bool,
}

/// The start a serving came from. Its row does not hold all of it; `run` is the
/// last good start there, which has the rest.
pub(super) fn request_of(model: &ServedModelStatus, run: Option<&Run>) -> ServeModelRequest {
    let run = run.map(|run| &run.config);
    ServeModelRequest {
        model_id: model.model_id.clone(),
        config: ModelServingConfig {
            provider: model.provider,
            profile_id: model.profile_id.clone(),
            device_mode: model.device_mode,
            device_id: model.device_id.clone(),
            gpu_layers: model.gpu_layers,
            tensor_split: model.tensor_split.clone(),
            cpu_moe_layers: run.and_then(|run| run.cpu_moe_layers),
            context_size: model.context_size,
            parallel_requests: run.and_then(|run| run.parallel_requests),
            keep_loaded: model.keep_loaded,
            model_alias: model.model_alias.clone(),
        },
    }
}

/// The same, with the last start there as it is recorded.
fn started_as(scheduler: &RequestScheduler, row: &ServedModelStatus) -> ServeModelRequest {
    let runs = scheduler.runs();
    let runs = runs.current().map(Runs::all).unwrap_or_default();
    let run = (runs.iter())
        .find(|run| run.model_id == row.model_id && run.config.profile_id == row.profile_id);
    request_of(row, run)
}

fn unavailable(reason: impl Into<String>) -> ScheduleRefusal {
    ScheduleRefusal::new(ErrorCode::CapabilityUnavailable, reason)
}

/// What the name stands for.
enum Named {
    Nothing,
    Served,
    Several,
    /// Somebody started it, or its start is not settled.
    Started(Box<ServedModelStatus>),
    Library(Meant),
}

/// A model of the library.
struct Meant {
    model_id: String,
    /// How it is started again.
    start: Option<Box<ServeModelRequest>>,
    /// It is loaded, and takes nobody, so that it can go for another.
    leaves: bool,
}

/// `going`: set to the model that is meant, if it is being unloaded.
async fn named(
    scheduler: &RequestScheduler,
    state: &AppState,
    policy: &AccessPolicy,
    profiles: &RuntimeProfilesSnapshot,
    asked: Asked<'_>,
    going: &mut Option<ServingKey>,
) -> pumas_library::Result<Named> {
    let priority = asked
        .caller
        .open_record()
        .map(|record| scheduler.priority_of(record.slot(), asked.caller))
        .unwrap_or_default();
    let Asked {
        caller,
        operation,
        model,
        profile,
        ..
    } = asked;
    let may_use = |id: &str| caller.decide(policy, id, operation).is_allowed();
    let ended = scheduler.core().ended;
    let served = state.api.get_serving_status().await?.snapshot.served_models;
    let mut unsettled = None;
    let mut leaves = None;
    let mut is_served = false;
    *going = None;
    for row in served.into_iter().filter(|row| {
        (row.model_id == model || row.model_alias.as_deref() == Some(model))
            && profile.is_none_or(|profile| row.profile_id.as_str() == profile)
    }) {
        match row.load_state {
            ServedModelLoadState::Loaded => {
                let key = super::key_of(&row);
                match scheduler.keeps_out(&key, priority) {
                    None => is_served = true,
                    // It takes nobody now.
                    Some(why) => {
                        if why == super::KeepsOut::Goes && may_use(&row.model_id) {
                            *going = Some(key);
                        }
                        leaves = Some(row);
                    }
                }
            }
            ServedModelLoadState::Failed if !super::outcome_unknown(&row) => {}
            // It is on its way out, so its next start is a new one.
            ServedModelLoadState::Unloading | ServedModelLoadState::Unloaded => {}
            _ => unsettled = Some(row),
        }
    }
    if scheduler.core().ended != ended {
        // What was read may be from before an unload that ended.
        return Box::pin(named(scheduler, state, policy, profiles, asked, going)).await;
    }
    if is_served {
        return Ok(Named::Served);
    }
    // A loaded model is meant, whatever else ran by that name before. If it
    // goes, it is loaded again the way it was.
    if let Some(row) = leaves {
        return Ok(match may_use(&row.model_id) {
            true => Named::Library(Meant {
                model_id: row.model_id.clone(),
                start: Some(Box::new(started_as(scheduler, &row))),
                leaves: true,
            }),
            false => Named::Nothing,
        });
    }
    if let Some(row) = unsettled {
        return Ok(match may_use(&row.model_id) {
            true => Named::Started(Box::new(row)),
            false => Named::Nothing,
        });
    }
    let runs: Vec<Run> = scheduler
        .runs()
        .current()
        .map(|runs| {
            runs.usable(profiles, profile)
                .filter(|run| {
                    run.model_id == model || run.config.model_alias.as_deref() == Some(model)
                })
                .filter(|run| may_use(&run.model_id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut found: Vec<(String, Option<Run>)> = Vec::new();
    for run in runs {
        // One of a model that was deleted since is of no use.
        if is_in_library(state, &run.model_id).await? {
            found.push((run.model_id.clone(), Some(run)));
        }
    }
    if !found.iter().any(|(id, _)| id == model)
        && may_use(model)
        && is_in_library(state, model).await?
    {
        found.push((model.to_owned(), None));
    }
    Ok(match found.len() {
        0 => Named::Nothing,
        1 => {
            let (model_id, run) = found.remove(0);
            let start = run.map(|run| {
                Box::new(ServeModelRequest {
                    model_id: run.model_id,
                    config: run.config,
                })
            });
            Named::Library(Meant {
                model_id,
                start,
                leaves: false,
            })
        }
        _ => Named::Several,
    })
}

/// What the scheduler can do for the request.
pub(super) async fn plan(
    scheduler: &RequestScheduler,
    state: &AppState,
    settings: &Settings,
    asked: Asked<'_>,
) -> pumas_library::Result<Plan> {
    let mut going = None;
    let planned = plan_now(scheduler, state, settings, asked, &mut going).await?;
    Ok(Plan { planned, going })
}

async fn plan_now(
    scheduler: &RequestScheduler,
    state: &AppState,
    settings: &Settings,
    asked: Asked<'_>,
    going: &mut Option<ServingKey>,
) -> pumas_library::Result<Planned> {
    let Asked { caller, model, .. } = asked;
    let policy = state.api.access_policy()?;
    let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    match named(scheduler, state, &policy, &profiles, asked, going).await? {
        Named::Nothing => Ok(Planned::NotOurs),
        Named::Served => Ok(Planned::Served),
        Named::Several => Ok(Planned::Refused(ScheduleRefusal::new(
            ErrorCode::AmbiguousModel,
            format!(
                "more than one library model that is not loaded goes by {model}; use the id of one"
            ),
        ))),
        Named::Started(row) => Ok(match may_not_load(settings, caller, model) {
            Some(refusal) => Planned::Refused(refusal),
            None => {
                let start = started_as(scheduler, &row);
                Planned::Load(Box::new(Load {
                    plan: load_plan(scheduler, state, &profiles, &start).await,
                    start,
                    joins: true,
                    unknown: super::outcome_unknown(&row),
                    profile_is_free: false,
                }))
            }
        }),
        Named::Library(Meant { leaves: true, .. }) if !may_load(settings, caller) => {
            Ok(Planned::Refused(ScheduleRefusal::new(
                ErrorCode::AccessDenied,
                format!("{model} is making way for another model, and this endpoint key may not have it loaded again. The owner of this Pumas can allow it"),
            )))
        }
        Named::Library(meant) => {
            // One that only makes way may stay after all, so the request waits
            // for that. Whether it can be loaded is asked again once it is gone.
            let may_stay = meant.leaves && going.is_none();
            plan_library(scheduler, state, settings, asked, &profiles, meant, may_stay)
            .await
        }
    }
}

/// Whether a model of these tasks is known not to do any of the operations, so
/// that it is not loaded in vain. Only said of plain text models: what others do
/// is known for sure when they run.
fn cannot_do(tasks: &[ServingTask], operations: &[OperationName]) -> bool {
    use ServingTask::{Chat, Completion, Decision, Embedding, Reranking};
    let text = |task| {
        matches!(
            task,
            &Chat | &Completion | &Decision | &Embedding | &Reranking
        )
    };
    // One that chats and completes nothing can be an audio-language model.
    let only_text = !tasks.is_empty() && tasks != [Chat] && tasks.iter().all(text);
    let others = [
        Capability::AudioTranscription,
        Capability::ImageGeneration,
        Capability::MeshGeneration,
        Capability::SpeechGeneration,
        Capability::VideoGeneration,
    ];
    let names: Vec<_> = others.into_iter().flat_map(capability_names).collect();
    only_text && !operations.is_empty() && operations.iter().all(|name| names.contains(name))
}

pub(super) fn may_load(settings: &Settings, caller: &Caller) -> bool {
    match caller.principal() {
        Principal::Owner => true,
        Principal::EndpointKey(id) => settings.keys_that_load.contains(id),
        _ => false,
    }
}

pub(super) fn without_leave(model: &str) -> String {
    format!("{model} is not loaded, and this endpoint key may not have models loaded. The owner of this Pumas can allow it")
}

/// Why this caller may not have a model loaded that it may use.
fn may_not_load(settings: &Settings, caller: &Caller, model: &str) -> Option<ScheduleRefusal> {
    (!may_load(settings, caller))
        .then(|| ScheduleRefusal::new(ErrorCode::AccessDenied, without_leave(model)))
}

async fn plan_library(
    scheduler: &RequestScheduler,
    state: &AppState,
    settings: &Settings,
    asked: Asked<'_>,
    profiles: &RuntimeProfilesSnapshot,
    meant: Meant,
    may_stay: bool,
) -> pumas_library::Result<Planned> {
    let Meant {
        model_id, start, ..
    } = meant;
    let Asked { caller, model, .. } = asked;
    let refused = |refusal| Ok(Planned::Refused(refusal));
    if let Some(refusal) = may_not_load(settings, caller, model) {
        return refused(refusal);
    }
    let (api, id) = (state.api.clone(), model_id.clone());
    let tasks = async move { api.model_serving_tasks(&id).await };
    let tasks = scheduler.reads().read(Of::Entry(model_id.clone()), tasks);
    if cannot_do(&tasks.await?, asked.operation) {
        return refused(ScheduleRefusal::new(
            ErrorCode::InvalidRequest,
            format!("{model} is a text model, which does not do this"),
        ));
    }
    if let Err(problem) = scheduler.runs().current().map(drop) {
        return refused(unavailable(match caller.is_owner() {
            true => format!("{model} is not loaded on demand: {problem}"),
            false => format!(
                "{model} is not loaded on demand, because the settings models last ran with cannot be read. The owner of this Pumas can repair that"
            ),
        }));
    }
    let cannot_be_loaded = |reason: String| {
        refused(unavailable(format!(
            "{model} cannot be loaded: {}",
            told(caller, &reason)
        )))
    };
    if !may_stay {
        if let Some(reason) = files_unavailable(state, &model_id).await? {
            return cannot_be_loaded(reason);
        }
    }
    let profile_is_free = start.is_none() && asked.profile.is_none();
    let request = match start {
        Some(request) => *request,
        None => {
            let profile = asked.profile.map(RuntimeProfileId::parse).transpose();
            let Ok(profile) = profile else {
                return Ok(Planned::NotOurs);
            };
            match computed(state, profiles, &model_id, profile.as_ref()).await? {
                Ok(request) => request,
                Err(reason) => return cannot_be_loaded(reason),
            }
        }
    };
    if !answers(state, &request, asked.endpoint) {
        return refused(ScheduleRefusal::new(
            ErrorCode::InvalidRequest,
            format!(
                "{model} runs on {}, which does not answer this route",
                crate::handlers::enum_name(&request.config.provider)
            ),
        ));
    }
    if !may_stay {
        if let Some(reason) = start_refusal(state, &request).await? {
            return cannot_be_loaded(reason);
        }
    }
    Ok(Planned::Load(Box::new(Load {
        plan: load_plan(scheduler, state, profiles, &request).await,
        start: request,
        joins: false,
        unknown: false,
        profile_is_free,
    })))
}

/// The settings a model that never ran is started with, or why there are none.
async fn computed(
    state: &AppState,
    profiles: &RuntimeProfilesSnapshot,
    model_id: &str,
    profile: Option<&RuntimeProfileId>,
) -> pumas_library::Result<Result<ServeModelRequest, String>> {
    let served = state.api.get_serving_status().await?.snapshot.served_models;
    // Unloading costs the next request for that model a load, so a profile that
    // another model fills is the last choice.
    let full = served.into_iter().filter(|row| {
        let id = &row.profile_id;
        !matches!(
            row.load_state,
            ServedModelLoadState::Unloaded | ServedModelLoadState::Failed
        ) && takes_whole_profile(&state.provider_registry, profiles, row.provider, id)
    });
    let full: Vec<_> = full.map(|row| row.profile_id).collect();
    let (api, model, profile) = (state.api.clone(), model_id.to_owned(), profile.cloned());
    let choice = async move {
        let full = |id: &RuntimeProfileId| full.contains(id);
        api.computed_serving_config(&model, profile.as_ref(), full)
            .await
    };
    let reads = state.request_scheduler.reads();
    Ok(
        match reads.read(Of::Model(model_id.to_owned()), choice).await? {
            ProfileChoice::Config(config) => {
                let request = ServeModelRequest {
                    model_id: model_id.to_owned(),
                    config: *config,
                };
                Ok(crate::handlers::request_with_effective_gateway_alias(state, request).await?)
            }
            ProfileChoice::None(reason) => Err(reason),
        },
    )
}

pub(super) fn answers(
    state: &AppState,
    request: &ServeModelRequest,
    endpoint: Option<OpenAiGatewayEndpoint>,
) -> bool {
    endpoint.is_none_or(|endpoint| {
        crate::handlers::provider_supports_openai_gateway_endpoint(
            request.config.provider,
            endpoint,
            &state.provider_registry,
        )
    })
}

/// Another way to load a model whose runtime profile was taken by another one
/// while requests waited, when there is one.
pub(super) async fn elsewhere(
    scheduler: &RequestScheduler,
    state: &AppState,
    model_id: &str,
) -> pumas_library::Result<Option<(LoadPlan, ServeModelRequest)>> {
    let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    let Ok(request) = computed(state, &profiles, model_id, None).await? else {
        return Ok(None);
    };
    if start_refusal(state, &request).await?.is_some() {
        return Ok(None);
    }
    let plan = load_plan(scheduler, state, &profiles, &request).await;
    Ok(Some((plan, request)))
}

/// What a start would be refused for. Memory is for the scheduler to judge,
/// when the model's turn comes.
async fn start_refusal(
    state: &AppState,
    request: &ServeModelRequest,
) -> pumas_library::Result<Option<String>> {
    let (api, start) = (state.api.clone(), request.clone());
    let check = async move { api.validate_model_serving_config(start).await };
    let of = Of::Model(request.model_id.clone());
    let checked = state.request_scheduler.reads().read(of, check).await?;
    Ok(checked
        .errors
        .into_iter()
        .find(|error| error.code != ModelServeErrorCode::InsufficientMemory)
        .map(|error| error.message))
}

async fn is_in_library(state: &AppState, model_id: &str) -> pumas_library::Result<bool> {
    let (library, model) = (state.api.model_library().clone(), model_id.to_owned());
    let entry = async move { Ok(library.get_model(&model).await?.is_some()) };
    let of = Of::Entry(model_id.to_owned());
    state.request_scheduler.reads().read(of, entry).await
}

async fn files_unavailable(
    state: &AppState,
    model_id: &str,
) -> pumas_library::Result<Option<String>> {
    let (api, model) = (state.api.clone(), model_id.to_owned());
    let check = async move { api.model_files_unavailable(&model).await };
    let of = Of::Model(model_id.to_owned());
    state.request_scheduler.reads().read(of, check).await
}

/// Why the model cannot be loaded like this now, memory aside.
pub(super) async fn not_loadable(
    state: &AppState,
    request: &ServeModelRequest,
) -> pumas_library::Result<Option<String>> {
    Ok(match files_unavailable(state, &request.model_id).await? {
        Some(reason) => Some(reason),
        None => start_refusal(state, request).await?,
    })
}

/// What the model is expected to take, started like this.
async fn needs(
    scheduler: &RequestScheduler,
    api: &Arc<PumasApi>,
    request: &ServeModelRequest,
) -> Needs {
    let needs = read_needs(scheduler, api, request).await;
    needs.unwrap_or_default()
}

/// The same. None when it cannot be read.
pub(super) async fn read_needs(
    scheduler: &RequestScheduler,
    api: &Arc<PumasApi>,
    request: &ServeModelRequest,
) -> Option<Needs> {
    let (api, start) = (api.clone(), request.clone());
    let estimate = async move { api.estimate_load(&start).await };
    let of = Of::Model(request.model_id.clone());
    match scheduler.reads().read(of, estimate).await {
        Ok(needs) => Some(Needs {
            gpu: needs.gpu_bytes,
            system: needs.system_bytes,
            spills: needs.spills,
        }),
        Err(error) => {
            tracing::warn!(%error, model = %request.model_id, "What a load needs is not known");
            None
        }
    }
}

async fn load_plan(
    scheduler: &RequestScheduler,
    state: &AppState,
    profiles: &RuntimeProfilesSnapshot,
    request: &ServeModelRequest,
) -> LoadPlan {
    let config = &request.config;
    let usual_time = scheduler.runs().current().ok().and_then(|runs| {
        runs.all()
            .iter()
            .find(|run| {
                run.model_id == request.model_id && run.config.profile_id == config.profile_id
            })
            .map(|run| run.load_ms)
    });
    LoadPlan {
        key: ServingKey::new(&request.model_id, config.profile_id.as_str()),
        needs: needs(scheduler, &state.api, request).await,
        takes_whole_profile: takes_whole_profile(
            &state.provider_registry,
            profiles,
            config.provider,
            &config.profile_id,
        ),
        usual_time,
    }
}

/// A library model that a request can have loaded, for the model list.
pub(crate) struct UnloadedModel {
    /// The name to ask for it by.
    pub(crate) name: String,
    pub(crate) profile_id: String,
    pub(crate) provider: RuntimeProviderId,
    pub(crate) context_size: Option<u32>,
    /// Why it cannot be loaded now.
    pub(crate) unavailable: Option<String>,
}

/// The models that ran before and are not served now, which this caller could
/// have loaded. None while scheduling is off.
pub(crate) async fn unloaded_models(
    state: &AppState,
    caller: &Caller,
) -> pumas_library::Result<Vec<UnloadedModel>> {
    let scheduler = &state.request_scheduler;
    if !scheduler
        .settings_in_use()
        .is_some_and(|settings| may_load(&settings, caller))
    {
        return Ok(Vec::new());
    }
    let policy = state.api.access_policy()?;
    let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    let served = state.api.get_serving_status().await?.snapshot.served_models;
    let runs: Vec<Run> = {
        let runs = scheduler.runs();
        let Ok(runs) = runs.current() else {
            return Ok(Vec::new());
        };
        runs.usable(&profiles, None)
            .filter(|run| {
                caller.decide(&policy, &run.model_id, &[]).is_allowed()
                    && !served.iter().any(|row| {
                        row.model_id == run.model_id
                            && row.load_state == ServedModelLoadState::Loaded
                    })
            })
            .cloned()
            .collect()
    };
    let mut models = Vec::new();
    for run in &runs {
        let model_id = &run.model_id;
        let alias = run.config.model_alias.as_ref().filter(|alias| {
            // One that means two models names neither.
            let same = |run: &&Run| run.config.model_alias.as_ref() == Some(*alias);
            runs.iter().filter(same).count() == 1
        });
        let request = ServeModelRequest {
            model_id: model_id.clone(),
            config: run.config.clone(),
        };
        models.push(async move {
            let answer = async {
                match is_in_library(state, model_id).await? {
                    true => not_loadable(state, &request).await.map(Some),
                    false => Ok(None),
                }
            };
            let unavailable = match tokio::time::timeout(SILENT_AFTER, answer).await {
                Ok(answer) => match answer? {
                    Some(unavailable) => unavailable,
                    None => return pumas_library::Result::Ok(None),
                },
                Err(_) => Some(NO_ANSWER.to_owned()),
            };
            Ok(Some(UnloadedModel {
                name: alias.unwrap_or(model_id).clone(),
                profile_id: run.config.profile_id.as_str().to_owned(),
                provider: run.config.provider,
                context_size: run.config.context_size,
                unavailable: unavailable.map(|reason| told(caller, &reason)),
            }))
        });
    }
    // Together, so that a drive that hangs holds the list up only once.
    let models = futures::future::try_join_all(models).await?;
    Ok(models.into_iter().flatten().collect())
}
