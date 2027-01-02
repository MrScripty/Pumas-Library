//! llama.cpp router serving adapter helpers.

use super::serving::{
    current_serving_snapshot, decorate_serving_snapshot, effective_gateway_alias_from_config,
    non_critical_failure_response, serving_error, Unserved,
};
use super::serving_llama_cpp_shared::{
    called_off, llama_cpp_runtime_support_error, profile_llama_cpp_runtime,
    provider_request_model_id, running_llama_cpp_version_dir, CalledOff, LoadWatch, LOAD_SILENCE,
};
use crate::provider_clients::LlamaModelState;
use crate::server::AppState;
use pumas_library::models::{
    ModelServeError, ModelServeErrorCode, RuntimeLifecycleState, RuntimeManagementMode,
    RuntimeProfileConfig, RuntimeProviderId, RuntimeProviderMode, ServeModelRequest,
    ServeModelResponse, ServedModelLoadState, ServedModelStatus,
};
use pumas_library::runtime_profiles::{
    OwnedRuntimeProfileObservation, RuntimeProfileLaunchOverrides,
};
use serde_json::Value;
use std::future::Future;
use std::time::Duration;
use tracing::warn;

pub(super) async fn serve_llama_cpp_router_model(
    state: &AppState,
    request: ServeModelRequest,
    load_operation: &pumas_library::serving::ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let profile = state
        .api
        .get_runtime_profiles_snapshot()
        .await?
        .snapshot
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id == request.config.profile_id);
    let Some(profile) = profile else {
        return non_critical_failure_response(
            state,
            serving_error(
                ModelServeErrorCode::ProfileNotFound,
                "selected llama.cpp router profile was not found",
                &request,
            ),
        )
        .await;
    };
    let endpoint = match state
        .api
        .resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::LlamaCpp,
            &request.model_id,
            Some(request.config.profile_id.clone()),
        )
        .await
    {
        Ok(endpoint) => endpoint,
        Err(_) => {
            warn!("failed to resolve llama.cpp router serving endpoint");
            return non_critical_failure_response(
                state,
                serving_error(
                    ModelServeErrorCode::EndpointUnavailable,
                    "selected llama.cpp router profile is not available",
                    &request,
                ),
            )
            .await;
        }
    };

    // A router someone else runs needs no llama.cpp installed here. A running
    // router keeps the version it started from; check that one. Only a router
    // that must start resolves the profile's version (and the launch below
    // takes the lease for it).
    if profile.management_mode == RuntimeManagementMode::Managed {
        let version_dir = match running_llama_cpp_version_dir(state, &request).await? {
            Some(version_dir) => version_dir,
            None => match profile_llama_cpp_runtime(state, &request).await? {
                Ok(runtime) => runtime.version_dir.clone(),
                Err(reason) => {
                    return non_critical_failure_response(
                        state,
                        serving_error(ModelServeErrorCode::MissingRuntime, reason, &request),
                    )
                    .await;
                }
            },
        };
        if let Some(error) = llama_cpp_runtime_support_error(&version_dir, &request) {
            return non_critical_failure_response(state, error).await;
        }
    }

    let router_model_id = provider_request_model_id(&request, &state.provider_registry);
    let owned = match managed_router_session(state, &request, &profile, &endpoint).await {
        Ok(owned) => owned,
        Err(error) => return non_critical_failure_response(state, error).await,
    };
    let ownership_matches = || match &owned {
        Some(owned) => state
            .api
            .observe_owned_runtime_profile(&request.config.profile_id)
            .map(|current| current.as_ref() == Some(owned))
            .map_err(|_| "llama.cpp router ownership could not be observed".to_string()),
        None => Ok(true),
    };
    let owns_listener = || match &owned {
        Some(owned) => state
            .api
            .owned_runtime_profile_has_listener(&request.config.profile_id, owned)
            .map_err(|_| {
                "llama.cpp router listener ownership could not be established".to_string()
            }),
        None => Ok(true),
    };
    let preparation_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let readiness = RouterReadiness {
        model_id: &router_model_id,
        deadline: preparation_deadline,
    };
    let ready = tokio::select! {
        ready = router_endpoint_after_launch(
            &state.llama_cpp_router_client,
            endpoint.as_str(),
            &request,
            readiness,
            ownership_matches,
            owns_listener,
        ) => ready,
        // Nothing was asked of the router yet.
        why = called_off(state, load_operation) => Err(serving_error(
            ModelServeErrorCode::ProviderLoadFailed,
            why.reason(),
            &request,
        )),
    };
    if let Err(error) = ready {
        return non_critical_failure_response(state, error).await;
    }
    let begin = |owned| {
        let profile_id = &request.config.profile_id;
        state
            .api
            .begin_owned_router_model_operation(profile_id, owned)
    };
    let mut operation = match &owned {
        Some(owned) => match match begin(owned) {
            // After a load of this model with an unknown outcome, the router may
            // be able to tell by now.
            Err(refused) => match ask_router(state, &request, true).await {
                Ok(RouterWord::Model(_)) => begin(owned),
                _ => Err(refused),
            },
            begun => begun,
        } {
            Ok(operation) => Some(operation),
            Err(error) => {
                return non_critical_failure_response(
                    state,
                    serving_error(
                        ModelServeErrorCode::ProviderLoadFailed,
                        router_operation_admission_message(&error),
                        &request,
                    ),
                )
                .await
            }
        },
        None => None,
    };
    if let Some(context) = request.config.context_size {
        let preparation = prepare_router_context(
            &state.llama_cpp_router_client,
            endpoint.as_str(),
            context,
            RouterReadiness {
                model_id: &router_model_id,
                deadline: preparation_deadline,
            },
            ownership_matches,
            owns_listener,
            || async {
                let operation = operation
                    .as_mut()
                    .ok_or("external llama.cpp router context cannot be changed")?;
                if owned
                    .as_ref()
                    .is_some_and(|owned| owned.context_size.is_some())
                {
                    return Err("llama.cpp router process has a fixed context override".into());
                }
                let snapshot = current_serving_snapshot(state)
                    .await
                    .map_err(|_| "llama.cpp router serving state could not be observed")?;
                ensure_router_context_change_allowed(
                    &snapshot,
                    &request.config.profile_id,
                    &request.model_id,
                )?;
                operation
                    .set_model_context(&router_model_id, context)
                    .await
                    .map_err(|_| {
                        "llama.cpp router model context could not be prepared".to_string()
                    })?;
                operation
                    .mark_mutating()
                    .map_err(|_| "llama.cpp router ownership changed before reload")?;
                Ok(())
            },
        )
        .await;
        if let Err(message) = preparation {
            return non_critical_failure_response(
                state,
                serving_error(ModelServeErrorCode::ProviderLoadFailed, message, &request),
            )
            .await;
        }
    }
    if let Some(operation) = operation.as_mut() {
        if operation.mark_loading(&router_model_id).is_err() {
            return non_critical_failure_response(
                state,
                serving_error(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "llama.cpp router ownership changed before model load",
                    &request,
                ),
            )
            .await;
        }
    }
    if let Err(mut error) = load_router_model(
        &state.llama_cpp_router_client,
        endpoint.as_str(),
        &request,
        &router_model_id,
        LOAD_SILENCE,
        called_off(state, load_operation),
        || Ok(ownership_matches()? && owns_listener()?),
    )
    .await
    {
        // A model that did not start leaves the router as it was, so it goes
        // on serving its other models.
        let client = &state.llama_cpp_router_client;
        let asked = async {
            let (endpoint, model) = (endpoint.as_str(), &router_model_id);
            let settled =
                failed_load_settled(client, endpoint, model, ownership_matches, owns_listener)
                    .await;
            // A load ends with the process it ran in.
            let gone = match owned {
                Some(_) => matches!(ownership_matches(), Ok(false)),
                None => !settled && client.router_is_gone(endpoint).await,
            };
            (settled, gone)
        };
        let (settled, gone) = tokio::select! {
            ended = asked => ended,
            () = state.shutdown_request.clone().requested() => (false, false),
        };
        // The router may still be busy with it, so it is not to be started again.
        if !settled && !gone {
            error.code = ModelServeErrorCode::Unknown;
        }
        if let Some(operation) = operation.filter(|_| settled) {
            if let Err(error) = operation.finish() {
                warn!(%error, "llama.cpp router operation could not be released after a failed load");
            }
        }
        return non_critical_failure_response(state, error).await;
    }
    if let Some(operation) = operation.as_mut() {
        // It is loaded. Whether it runs as asked is still to be shown.
        operation.mark_mutating()?;
    }
    if let Some(context) = request.config.context_size {
        let proof_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let proof = async {
            if !ownership_matches()? || !owns_listener()? {
                return Err(
                    "llama.cpp router ownership changed before context verification".to_string(),
                );
            }
            let catalog = state
                .llama_cpp_router_client
                .router_context_catalog(endpoint.as_str(), &router_model_id, false, proof_deadline)
                .await?;
            if !ownership_matches()? || !owns_listener()? {
                return Err(
                    "llama.cpp router ownership changed during context verification".into(),
                );
            }
            if !catalog.selected_loaded || catalog.context_size != Some(context) {
                return Err(
                    "llama.cpp router loaded model context does not match the request".into(),
                );
            }
            state
                .llama_cpp_router_client
                .verify_router_runtime_context(
                    endpoint.as_str(),
                    &router_model_id,
                    context,
                    proof_deadline,
                )
                .await?;
            if !ownership_matches()? || !owns_listener()? {
                return Err(
                    "llama.cpp router ownership changed during runtime context verification".into(),
                );
            }
            Ok(())
        }
        .await;
        if let Err(message) = proof {
            return non_critical_failure_response(
                state,
                serving_error(ModelServeErrorCode::ProviderLoadFailed, message, &request),
            )
            .await;
        }
    }
    let gateway_alias = effective_gateway_alias_from_config(&request);
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(gateway_alias.clone()),
        provider: RuntimeProviderId::LlamaCpp,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: request.config.gpu_layers,
        tensor_split: request.config.tensor_split.clone(),
        context_size: request.config.context_size,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(endpoint),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    };
    let publication = match &owned {
        Some(owned) => state
            .api
            .record_served_model_for_operation_and_owned_profile(
                load_operation,
                status.clone(),
                owned,
            ),
        None => state
            .api
            .record_served_model_for_operation(load_operation, status.clone()),
    };
    let mut snapshot = match publication {
        Ok(snapshot) => snapshot,
        Err(_) => {
            return non_critical_failure_response(
                state,
                serving_error(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "llama.cpp router ownership changed before serving publication",
                    &request,
                ),
            )
            .await
        }
    };
    // Keep router exclusion until Loaded is visible: releasing it earlier would
    // let another operation on this model observe it unloaded and rewrite its
    // preset entry, which reloads it, or start before this load is published.
    if let Some(operation) = operation {
        operation.finish()?;
    }
    decorate_serving_snapshot(state, &mut snapshot);

    Ok(serde_json::to_value(ServeModelResponse {
        success: true,
        error: None,
        loaded: true,
        loaded_models_unchanged: false,
        status: Some(status),
        load_error: None,
        snapshot: Some(snapshot),
    })?)
}

/// The router loads or unloads another model.
fn router_is_busy(error: &pumas_library::PumasError) -> bool {
    matches!(error, pumas_library::PumasError::Other(message)
        if message == "Router model operation is busy")
}

fn router_operation_admission_message(error: &pumas_library::PumasError) -> &'static str {
    match error {
        pumas_library::PumasError::Other(message)
            if message
                == "Router model state is uncertain; explicitly stop and restart the profile" =>
        {
            "llama.cpp router model state is uncertain; explicitly stop and restart the profile"
        }
        _ if router_is_busy(error) => {
            "this llama.cpp router is loading or unloading a model; wait until it is done, or stop that load"
        }
        _ => "llama.cpp router model operation ownership is unavailable",
    }
}

async fn prepare_router_context<F, Fut>(
    client: &crate::provider_clients::LlamaCppRouterClient,
    endpoint: &str,
    context: u32,
    readiness: RouterReadiness<'_>,
    mut ownership_matches: impl FnMut() -> Result<bool, String>,
    mut owns_listener: impl FnMut() -> Result<bool, String>,
    set_context: F,
) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let model_id = readiness.model_id;
    let deadline = readiness.deadline;
    if !ownership_matches()? || !owns_listener()? {
        return Err("llama.cpp router ownership changed before context preparation".into());
    }
    let catalog = client
        .router_context_catalog(endpoint, model_id, false, deadline)
        .await?;
    if !ownership_matches()? || !owns_listener()? {
        return Err("llama.cpp router ownership changed during context preparation".into());
    }
    if catalog.context_size == Some(context) {
        return Ok(());
    }
    // Each model's context lives in its own preset entry. llama.cpp's
    // `GET /models?reload=1` unloads only a running model whose entry changed
    // and leaves the others running, so only the selected model must be
    // unloaded before its entry is rewritten.
    if !catalog.selected_unloaded {
        return Err(format!(
            "llama.cpp router is running this model with {}; unload it before serving it with context {context}, because applying a new context reloads the model",
            catalog
                .context_size
                .map_or("its default context".to_string(), |size| format!(
                    "context {size}"
                ))
        ));
    }
    tokio::time::timeout_at(deadline, set_context())
        .await
        .map_err(|_| "llama.cpp router context preparation exceeded its deadline")??;
    if !ownership_matches()? || !owns_listener()? {
        return Err("llama.cpp router ownership changed before preset reload".into());
    }
    let catalog = client
        .router_context_catalog(endpoint, model_id, true, deadline)
        .await?;
    if !ownership_matches()? || !owns_listener()? {
        return Err("llama.cpp router ownership changed during preset reload".into());
    }
    if !catalog.selected_unloaded || catalog.context_size != Some(context) {
        return Err("llama.cpp router reloaded model context does not match the request".into());
    }
    Ok(())
}

struct RouterReadiness<'a> {
    model_id: &'a str,
    deadline: tokio::time::Instant,
}

async fn load_router_model(
    client: &crate::provider_clients::LlamaCppRouterClient,
    endpoint: &str,
    request: &ServeModelRequest,
    model_id: &str,
    silence: Duration,
    called_off: impl Future<Output = CalledOff>,
    owned: impl Fn() -> Result<bool, String>,
) -> Result<(), ModelServeError> {
    let owned = || -> Result<(), String> {
        match owned()? {
            true => Ok(()),
            false => Err("llama.cpp router owned process exited or changed during the load".into()),
        }
    };
    let load = async {
        owned()?;
        let mut watch = LoadWatch::new(silence, tokio::time::Instant::now());
        let mut asked = std::pin::pin!(client.load_model(endpoint, model_id));
        loop {
            tokio::select! {
                answer = &mut asked, if !watch.accepted => {
                    answer.map_err(|reason| {
                        format!("llama.cpp router could not load the selected model: {reason}")
                    })?;
                    watch.accepted(tokio::time::Instant::now());
                }
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
            owned()?;
            // It can be too busy to answer; it is asked again until it was
            // silent for too long.
            let answer_by = watch
                .gives_up_at()
                .min(tokio::time::Instant::now() + Duration::from_secs(10));
            let heard = client
                .router_model_state(endpoint, model_id, watch.accepted, answer_by)
                .await;
            owned()?;
            if let Some(ended) = watch.ended(tokio::time::Instant::now(), heard) {
                return ended;
            }
        }
    };
    let ended = tokio::select! {
        ended = load => ended,
        why = called_off => {
            // The router goes on with it unless it is told. When Pumas quits, its
            // own routers end, and one that someone else runs may go on.
            if why == CalledOff::Stopped && owned().is_ok() {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                let _ = tokio::time::timeout_at(deadline, async {
                    client.unload_model(endpoint, model_id).await?;
                    until_unloaded(client, endpoint, model_id, deadline, || None).await;
                    Ok::<_, String>(())
                })
                .await;
            }
            Err(why.reason())
        }
    };
    ended
        .map_err(|message| serving_error(ModelServeErrorCode::ProviderLoadFailed, message, request))
}

/// The answer to an unload after which the model is loaded as before.
async fn still_there(state: &AppState, why: &str) -> pumas_library::Result<Option<Unserved>> {
    Ok(Some(
        serde_json::to_value(pumas_library::models::UnserveModelResponse {
            success: true,
            error: Some(why.to_string()),
            unloaded: false,
            force_also_stops: Vec::new(),
            snapshot: Some(current_serving_snapshot(state).await?),
        })?
        .into(),
    ))
}

/// How long an unload may take after the router accepted it. The router ends the
/// process of a model that does not stop by itself after 10 seconds.
const UNLOAD_ENDS_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 15 });

/// What became of a model that its router was told to unload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterUnload {
    Unloaded,
    /// The router ended, and its models with it.
    RouterEnded,
    /// The router still has it, or has it again: it loads a model by itself
    /// when a request for it arrives.
    Stays,
    /// The router did not say.
    Unknown,
}

/// Wait until the model is unloaded. The router accepts an unload at once, and
/// goes on calling the model loaded until its process has ended and given its
/// memory back. `ended`: whether the router ended, if Pumas runs it and so knows.
async fn until_unloaded(
    client: &crate::provider_clients::LlamaCppRouterClient,
    endpoint: &str,
    model_id: &str,
    deadline: tokio::time::Instant,
    ended: impl Fn() -> Option<bool>,
) -> AfterUnload {
    let mut last = AfterUnload::Unknown;
    let asks = async {
        loop {
            if ended() == Some(true) {
                return AfterUnload::RouterEnded;
            }
            // One question that gets no answer does not take all the time. It may
            // pass the deadline, which then ends it: that says nothing about the
            // router, so what it said before still counts.
            let answer_by = tokio::time::Instant::now() + Duration::from_secs(3);
            let state = client.router_model_state(endpoint, model_id, false, answer_by);
            let state = state.await;
            if matches!(state, Ok(None)) {
                // To ask whether it is gone may take all the time that is left.
                last = AfterUnload::Unknown;
            }
            last = match state {
                Ok(Some(LlamaModelState::Unloaded)) => return AfterUnload::Unloaded,
                Ok(Some(LlamaModelState::Loaded | LlamaModelState::Loading)) => AfterUnload::Stays,
                Ok(None) if ended().is_none() && client.router_is_gone(endpoint).await => {
                    return AfterUnload::RouterEnded
                }
                // It is busy, or names a state on the way there.
                Ok(None) | Err(_) => AfterUnload::Unknown,
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let after = tokio::time::timeout_at(deadline, asks).await;
    after.unwrap_or(last)
}

/// Whether a load that failed is over: the router Pumas still owns reports
/// the model unloaded. When it cannot be asked, the load may still be going on,
/// so its outcome stays unknown.
async fn failed_load_settled(
    client: &crate::provider_clients::LlamaCppRouterClient,
    endpoint: &str,
    model_id: &str,
    ownership_matches: impl Fn() -> Result<bool, String>,
    owns_listener: impl Fn() -> Result<bool, String>,
) -> bool {
    let owned = || matches!((ownership_matches(), owns_listener()), (Ok(true), Ok(true)));
    if !owned() {
        return false;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let state = client
        .router_model_state(endpoint, model_id, false, deadline)
        .await;
    matches!(state, Ok(Some(LlamaModelState::Unloaded))) && owned()
}

/// What a router says now about a model whose load ended without success, for
/// one who is not told by the load. A router goes on loading after its caller
/// gave up; the answers of other runtimes are final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouterWord {
    /// The profile runs no router, or none that could still be loading.
    NoRouter,
    /// Nothing listens any more where someone else ran it, so its loads ended.
    Gone,
    /// It does not answer, or not in a way that can be used.
    Nothing,
    Model(LlamaModelState),
}

/// `take_over`: the caller starts the model there now, also when the router still
/// has it or loads it.
pub(crate) async fn ask_router(
    state: &AppState,
    request: &ServeModelRequest,
    take_over: bool,
) -> pumas_library::Result<RouterWord> {
    let profile_id = &request.config.profile_id;
    let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    let is_router = profiles.profiles.iter().any(|profile| {
        profile.profile_id == *profile_id
            && profile.provider_mode == RuntimeProviderMode::LlamaCppRouter
    });
    let runs = !profiles.statuses.iter().any(|status| {
        status.profile_id == *profile_id
            && matches!(
                status.state,
                // Its loads end with it.
                RuntimeLifecycleState::Stopping
                    | RuntimeLifecycleState::Stopped
                    | RuntimeLifecycleState::Failed
            )
    });
    if !is_router || !runs {
        return Ok(RouterWord::NoRouter);
    }
    let endpoint = state
        .api
        .resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::LlamaCpp,
            &request.model_id,
            Some(profile_id.clone()),
        )
        .await?;
    let model = provider_request_model_id(request, &state.provider_registry);
    let owned = state.api.observe_owned_runtime_profile(profile_id)?;
    let owned = owned.as_ref();
    // Of a load that ends unknown from here on, the answer tells nothing.
    let unknown = state.api.unknown_router_loads(profile_id, owned)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let answer = state
        .llama_cpp_router_client
        .router_model_state(endpoint.as_str(), &model, false, deadline)
        .await;
    let word = match answer {
        Ok(Some(answer)) => RouterWord::Model(answer),
        _ if owned.is_none()
            && (state.llama_cpp_router_client)
                .router_is_gone(endpoint.as_str())
                .await =>
        {
            RouterWord::Gone
        }
        _ => return Ok(RouterWord::Nothing),
    };
    // Until it is settled the model is loaded nowhere else, and a router of Pumas
    // is closed to other loads.
    let ended = word != RouterWord::Model(LlamaModelState::Loading)
        && word != RouterWord::Model(LlamaModelState::Loaded);
    if take_over || ended {
        let api = &state.api;
        api.settle_router_load(profile_id, owned, &unknown, &model)?;
    }
    Ok(word)
}

async fn router_endpoint_after_launch(
    client: &crate::provider_clients::LlamaCppRouterClient,
    endpoint: &str,
    request: &ServeModelRequest,
    readiness: RouterReadiness<'_>,
    mut ownership_matches: impl FnMut() -> Result<bool, String>,
    mut owns_listener: impl FnMut() -> Result<bool, String>,
) -> Result<(), ModelServeError> {
    let deadline = readiness.deadline;
    let result = tokio::time::timeout_at(deadline, async {
        loop {
            if !ownership_matches()? {
                return Err(
                    "llama.cpp router owned process exited or changed during startup".to_string(),
                );
            }
            if owns_listener()? {
                let ready = client
                    .router_catalog_ready(endpoint, readiness.model_id, false, deadline)
                    .await?;
                if !ownership_matches()? || !owns_listener()? {
                    return Err(
                        "llama.cpp router owned process exited or changed during startup"
                            .to_string(),
                    );
                }
                if ready {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err("llama.cpp router profile started but its model endpoint is not reachable".into())
    });
    result
        .map_err(|message| serving_error(ModelServeErrorCode::ProviderLoadFailed, message, request))
}

/// Rewriting a model's preset entry reloads only that model, so only a
/// published Loaded row for the same model on this profile blocks it.
fn ensure_router_context_change_allowed(
    snapshot: &pumas_library::models::ServingStatusSnapshot,
    profile_id: &pumas_library::models::RuntimeProfileId,
    model_id: &str,
) -> Result<(), String> {
    if let Some(current) = snapshot.served_models.iter().find(|model| {
        model.model_id.trim() == model_id.trim()
            && &model.profile_id == profile_id
            && model.load_state == ServedModelLoadState::Loaded
    }) {
        return Err(format!(
            "Pumas already serves this model with {} on the llama.cpp router profile; unload it before changing its context size, because applying a new context reloads the model",
            current
                .context_size
                .map_or("its default context".to_string(), |size| format!(
                    "context {size}"
                ))
        ));
    }
    Ok(())
}

/// `by_owner`: the caller holds the model's [`pumas_library::serving::ServingUnload`]
/// for the whole unload. The scheduler keeps requests out itself.
pub(super) async fn unserve_llama_cpp_router_model(
    state: &AppState,
    by_owner: bool,
    request_model_id: &str,
    profile_id: &pumas_library::models::RuntimeProfileId,
    model_alias: &str,
) -> pumas_library::Result<Option<Unserved>> {
    let endpoint = match state
        .api
        .resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::LlamaCpp,
            request_model_id,
            Some(profile_id.clone()),
        )
        .await
    {
        Ok(endpoint) => endpoint,
        Err(_) => {
            warn!("failed to resolve llama.cpp router unload endpoint");
            return Ok(Some(
                serde_json::to_value(pumas_library::models::UnserveModelResponse {
                    success: true,
                    error: Some("llama.cpp router endpoint is not available".to_string()),
                    unloaded: false,
                    force_also_stops: Vec::new(),
                    snapshot: Some(current_serving_snapshot(state).await?),
                })?
                .into(),
            ));
        }
    };
    if !by_owner && (state.api).is_serving_unload(request_model_id, profile_id) {
        return still_there(state, "the model is already being unloaded").await;
    }
    let owned = state.api.observe_owned_runtime_profile(profile_id)?;
    let managed = state
        .api
        .get_runtime_profiles_snapshot()
        .await?
        .snapshot
        .profiles
        .iter()
        .any(|profile| {
            &profile.profile_id == profile_id
                && profile.management_mode == RuntimeManagementMode::Managed
        });
    let mut operation = if managed {
        let owned = owned.as_ref().ok_or_else(|| {
            pumas_library::PumasError::Other(
                "llama.cpp router unload has no owned process identity".into(),
            )
        })?;
        if owned.endpoint_url != endpoint {
            return Err(pumas_library::PumasError::Other(
                "llama.cpp router unload endpoint differs from the owned listener".into(),
            ));
        }
        match state
            .api
            .begin_owned_router_model_operation(profile_id, owned)
        {
            Ok(operation) => Some(operation),
            Err(error) => {
                let told = serde_json::to_value(pumas_library::models::UnserveModelResponse {
                    success: true,
                    error: Some(router_operation_admission_message(&error).into()),
                    unloaded: false,
                    force_also_stops: Vec::new(),
                    snapshot: Some(current_serving_snapshot(state).await?),
                })?;
                return Ok(Some(Unserved {
                    told,
                    busy: router_is_busy(&error),
                }));
            }
        }
    } else {
        None
    };
    let router_model_id = request_model_id.trim();
    if let Some(operation) = operation.as_mut() {
        // If it is left in doubt, the router's word about the model settles it.
        operation.mark_loading(router_model_id)?;
    }
    // Has the router looked at again, which settles what is in doubt.
    let look_again = || drop((state.api).begin_serving_unload(request_model_id, profile_id));
    // Whether it was accepted. Without an answer it may have been.
    let accepted = tokio::select! {
        told = state
            .llama_cpp_router_client
            .unload_model(endpoint.as_str(), router_model_id) => told,
        () = state.shutdown_request.clone().requested() => Ok(()),
    };
    if accepted.is_err() {
        warn!("llama.cpp router model unload failed");
        drop(operation);
        look_again();
        return still_there(
            state,
            "llama.cpp router could not unload the selected model",
        )
        .await;
    }
    // Until its process ended it holds its memory, and the router calls it
    // loaded: off the list now, it would be put back there.
    let deadline = tokio::time::Instant::now() + UNLOAD_ENDS_WITHIN;
    // While Pumas stops its router, the models there still hold their memory.
    let ended = || {
        let owned = owned.as_ref().filter(|_| managed)?;
        let now = state.api.observe_owned_runtime_profile(profile_id);
        Some(now.is_ok_and(|now| {
            now.is_none_or(|now| now.generation != owned.generation || now.pid.is_none())
        }))
    };
    let after = tokio::select! {
        after = until_unloaded(
            &state.llama_cpp_router_client,
            endpoint.as_str(),
            router_model_id,
            deadline,
            ended,
        ) => after,
        () = state.shutdown_request.clone().requested() => AfterUnload::Unknown,
    };
    let error = match after {
        AfterUnload::Unloaded | AfterUnload::RouterEnded => None,
        AfterUnload::Stays => {
            Some("llama.cpp router still has the model loaded, or loaded it again for a request")
        }
        AfterUnload::Unknown => Some("llama.cpp router did not say whether the model is unloaded"),
    };
    if let Some(error) = error {
        warn!(?after, "llama.cpp router did not end an unload it accepted");
        match operation {
            Some(operation) if after == AfterUnload::Stays => {
                // Fails when its router is being stopped; then it stays in doubt.
                let _ = operation.finish();
            }
            operation => drop(operation),
        }
        look_again();
        return still_there(state, error).await;
    }
    if managed && after == AfterUnload::RouterEnded {
        // Its models are taken off the list with it.
        return Ok(Some(
            serde_json::to_value(pumas_library::models::UnserveModelResponse {
                success: true,
                error: None,
                unloaded: true,
                force_also_stops: Vec::new(),
                snapshot: Some(current_serving_snapshot(state).await?),
            })?
            .into(),
        ));
    }
    if let Some(owned) = owned.as_ref().filter(|_| managed) {
        if state
            .api
            .observe_owned_runtime_profile(profile_id)?
            .as_ref()
            != Some(owned)
            || !state
                .api
                .owned_runtime_profile_has_listener(profile_id, owned)?
        {
            return Err(pumas_library::PumasError::Other(
                "llama.cpp router ownership changed during unload".into(),
            ));
        }
    }
    let mut snapshot = match owned.as_ref().filter(|_| managed) {
        Some(owned) => {
            state
                .api
                .record_unserved_model_for_owned_profile(
                    request_model_id,
                    RuntimeProviderId::LlamaCpp,
                    profile_id,
                    model_alias,
                    owned,
                )
                .await?
        }
        None => {
            state
                .api
                .record_unserved_model(
                    request_model_id,
                    Some(RuntimeProviderId::LlamaCpp),
                    Some(profile_id),
                    Some(model_alias),
                )
                .await?
        }
    };
    if let Some(operation) = operation {
        operation.finish()?;
    }
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(Some(
        serde_json::to_value(pumas_library::models::UnserveModelResponse {
            success: true,
            error: None,
            unloaded: true,
            force_also_stops: Vec::new(),
            snapshot: Some(snapshot),
        })?
        .into(),
    ))
}

async fn managed_router_session(
    state: &AppState,
    request: &ServeModelRequest,
    profile: &RuntimeProfileConfig,
    endpoint: &pumas_library::models::RuntimeEndpointUrl,
) -> Result<Option<OwnedRuntimeProfileObservation>, ModelServeError> {
    if profile.management_mode != RuntimeManagementMode::Managed {
        return Ok(None);
    }
    let failure =
        |message| serving_error(ModelServeErrorCode::ProviderLoadFailed, message, request);
    let current = state
        .api
        .observe_owned_runtime_profile(&request.config.profile_id)
        .map_err(|_| failure("llama.cpp router process ownership could not be observed"))?;
    let active_unowned = if current.is_none() {
        let snapshot = state
            .api
            .get_runtime_profiles_snapshot()
            .await
            .map_err(|_| failure("llama.cpp router profile status could not be observed"))?;
        snapshot.snapshot.statuses.iter().any(|status| {
            status.profile_id == request.config.profile_id
                && !matches!(
                    status.state,
                    pumas_library::models::RuntimeLifecycleState::Stopped
                        | pumas_library::models::RuntimeLifecycleState::Failed
                )
        })
    } else {
        false
    };
    select_router_session(current, active_unowned, request, endpoint, || {
        launch_llama_cpp_router_profile(state, request, profile)
    })
    .await
    .map(Some)
}

async fn select_router_session<F, Fut>(
    current: Option<OwnedRuntimeProfileObservation>,
    active_unowned: bool,
    request: &ServeModelRequest,
    endpoint: &pumas_library::models::RuntimeEndpointUrl,
    launch: F,
) -> Result<OwnedRuntimeProfileObservation, ModelServeError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<OwnedRuntimeProfileObservation, ModelServeError>>,
{
    let failure =
        |message| serving_error(ModelServeErrorCode::ProviderLoadFailed, message, request);
    let owned = match current {
        Some(owned)
            if owned.pid.is_none()
                && matches!(
                    owned.state,
                    pumas_library::models::RuntimeLifecycleState::Stopped
                        | pumas_library::models::RuntimeLifecycleState::Failed
                ) =>
        {
            launch().await?
        }
        Some(owned) => owned,
        None if active_unowned => {
            return Err(failure(
                "llama.cpp router has an active process without owned launch identity",
            ))
        }
        None => launch().await?,
    };
    if owned.state != pumas_library::models::RuntimeLifecycleState::Running
        || owned.pid.is_none()
        || &owned.endpoint_url != endpoint
    {
        return Err(failure(
            "llama.cpp router owned process is not running at the selected endpoint",
        ));
    }
    if owned.context_size.is_some()
        && request.config.context_size.is_some()
        && request.config.context_size != owned.context_size
    {
        return Err(failure(
            "Stop the llama.cpp router profile before changing its context size",
        ));
    }
    Ok(owned)
}

async fn launch_llama_cpp_router_profile(
    state: &AppState,
    request: &ServeModelRequest,
    profile: &RuntimeProfileConfig,
) -> Result<OwnedRuntimeProfileObservation, ModelServeError> {
    let failure =
        |message| serving_error(ModelServeErrorCode::ProviderLoadFailed, message, request);
    let runtime = profile_llama_cpp_runtime(state, request)
        .await
        .map_err(|_| failure("llama.cpp router runtime could not be resolved"))?;
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(reason) => {
            return Err(serving_error(
                ModelServeErrorCode::MissingRuntime,
                reason,
                request,
            ))
        }
    };
    let receipt = state
        .api
        .launch_runtime_profile_for_model_with_receipt(
            request.config.profile_id.clone(),
            &runtime.tag,
            &runtime.version_dir,
            Some(&request.model_id),
            Some(llama_cpp_router_launch_overrides(request, profile)),
        )
        .await
        .map_err(|_| failure("llama.cpp router runtime could not be launched"))?;
    if !receipt.response.success {
        return Err(failure(
            "llama.cpp router profile did not start for the selected model",
        ));
    }
    receipt
        .observation
        .ok_or_else(|| failure("llama.cpp router launch has no owned process identity"))
}

fn llama_cpp_router_launch_overrides(
    _request: &ServeModelRequest,
    profile: &RuntimeProfileConfig,
) -> RuntimeProfileLaunchOverrides {
    RuntimeProfileLaunchOverrides {
        device: Some(profile.device.clone()),
        context_size: None,
    }
}

#[cfg(test)]
#[path = "serving_llama_cpp_router_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "serving_llama_cpp_owned_router_tests.rs"]
mod owned_router_tests;
