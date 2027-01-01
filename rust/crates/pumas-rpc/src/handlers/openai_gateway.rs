//! OpenAI-compatible gateway handlers backed by Pumas serving state.

use super::engine_exit::EngineWatch;
use super::gateway_stream::{self, GenerationCancellation, GenerationTransport};
use super::openai_gateway_onnx::handle_onnx_request;
use super::remote_requests;
use crate::access::{self, Caller};
use crate::contract::model_operations::{Availability, Capability};
use crate::contract::PublicError;
use crate::http_transport::RequestDisconnect;
use crate::provider_clients::ProviderHttp;
use crate::request_record::RequestRecord;
use crate::request_scheduler::{Asked, ScheduleRefusal, UnloadedModel, Waited};
use crate::server::AppState;
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use futures::StreamExt;
use pumas_app_manager::{
    ModelSlot, SlotState, TorchClient, TorchCompatibilityError, TorchHandshakeFailure,
    TorchImageError, TorchImageRequest, GENERATION_CONNECT_TIMEOUT,
};
use pumas_library::access::{Denial, ExecutionLocation, OperationName};
use pumas_library::models::{
    ModelServeErrorCode, RuntimeEndpointUrl, RuntimeLifecycleState, RuntimeProviderId,
    ServedModelLoadState, ServedModelStatus, ServingStatusSnapshot,
};
use pumas_library::remote_providers::DiscoveredRemoteModel;
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use pumas_library::{OpenAiGatewayEndpoint, ProviderRegistry};
use pumas_scheduler::ServingKey;
use serde_json::{json, Map, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;

const OPENAI_CHAT_COMPLETIONS_BODY_BYTES: usize = 32 * 1024 * 1024;
const OPENAI_COMPLETIONS_BODY_BYTES: usize = 32 * 1024 * 1024;
const OPENAI_EMBEDDINGS_BODY_BYTES: usize = 32 * 1024 * 1024;
const OPENAI_GATEWAY_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const GENERATION_CANCELLED: &str = "The generation ended before a result: the caller disconnected, the owner of this Pumas stopped the model, or Pumas is shutting down. The provider outcome is unknown; do not assume it was not run.";
/// Total timeout for non-generation gateway routes (models, embeddings, rerank).
/// Generation routes never use this budget.
const OPENAI_GATEWAY_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The one shared generation transport seam for current and future generation
/// routes (`/v1/chat/completions`, `/v1/completions`, and image generation
/// through `TorchClient`).
///
/// Connection establishment is bounded by [`GENERATION_CONNECT_TIMEOUT`]; no
/// total, response-read, idle, or elapsed deadline is set, so an admitted
/// generation may remain connected and silent until its terminal result (see
/// `docs/contracts/generation-lifetime.md`). Non-generation routes
/// (models, embeddings, health, startup, loading, installation, shutdown)
/// keep their independently bounded policies and must not use this client.
pub(super) fn generation_http_client() -> &'static ProviderHttp {
    static GENERATION_HTTP_CLIENT: OnceLock<ProviderHttp> = OnceLock::new();
    GENERATION_HTTP_CLIENT.get_or_init(|| {
        ProviderHttp::build(|builder| {
            builder
                .connect_timeout(GENERATION_CONNECT_TIMEOUT)
                .retry(reqwest::retry::never())
        })
        .expect("failed to build generation HTTP client")
    })
}

#[derive(Clone, Debug)]
pub(crate) enum TorchLiveCheckError {
    ProcessIdentity,
    Handshake(TorchHandshakeFailure),
    Slots,
    ModelNotReady,
    /// The model's slot for this work is still loading.
    ModelLoading,
    /// The sidecar gave no answer in time and there is no earlier answer of
    /// this session to stand in: it may be busy or unreachable.
    Unanswered,
}

impl TorchLiveCheckError {
    /// The reason every request path refuses with when retrying can help (the
    /// runtime is busy, or still loading the model), or `None` when the path
    /// words the failure itself. One place, so no request path can tell a
    /// loading model to be served again.
    pub(crate) fn retry_reason(&self) -> Option<&'static str> {
        match self {
            Self::Unanswered => Some(TORCH_UNANSWERED),
            Self::ModelLoading => Some(TORCH_MODEL_LOADING),
            Self::ProcessIdentity | Self::Handshake(_) | Self::Slots | Self::ModelNotReady => None,
        }
    }
}

fn torch_process_is_current(
    observation: Option<&OwnedRuntimeProfileObservation>,
    endpoint: &RuntimeEndpointUrl,
) -> bool {
    match observation {
        Some(observation) => {
            observation.state == RuntimeLifecycleState::Running
                && &observation.endpoint_url == endpoint
        }
        // Gateway unit fixtures use an in-process TCP stub rather than a
        // managed runtime. Production Torch serving is always profile-owned.
        #[cfg(test)]
        None => true,
        #[cfg(not(test))]
        None => false,
    }
}

fn torch_process_is_stable(
    before: Option<&OwnedRuntimeProfileObservation>,
    after: Option<&OwnedRuntimeProfileObservation>,
    endpoint: &RuntimeEndpointUrl,
) -> bool {
    before == after
        && torch_process_is_current(before, endpoint)
        && torch_process_is_current(after, endpoint)
}

/// The Torch work a served model is checked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TorchWork {
    Image,
    Video,
    /// Speech recognition (`audio_transcription`).
    Transcription,
    /// Speech synthesis (`speech_generation`).
    Speech,
    TextEmbedding,
    TextRerank,
}

impl TorchWork {
    fn capability(self) -> &'static str {
        use pumas_app_manager::torch_client as torch;
        match self {
            Self::Image => torch::TORCH_IMAGE_GENERATION_CAPABILITY,
            Self::Video => torch::TORCH_VIDEO_GENERATION_CAPABILITY,
            Self::Transcription => torch::TORCH_AUDIO_TRANSCRIPTION_CAPABILITY,
            Self::Speech => torch::TORCH_SPEECH_GENERATION_CAPABILITY,
            Self::TextEmbedding => torch::TORCH_TEXT_EMBEDDING_CAPABILITY,
            Self::TextRerank => torch::TORCH_RERANK_CAPABILITY,
        }
    }

    fn supports(self, slot_type: Option<&str>) -> bool {
        use pumas_app_manager::torch_client as torch;
        match self {
            Self::Image => slot_type == Some(torch::TORCH_IMAGE_MODEL_TYPE),
            Self::Video => slot_type == Some(torch::TORCH_VIDEO_MODEL_TYPE),
            Self::Transcription => slot_type == Some(torch::TORCH_SPEECH_RECOGNITION_MODEL_TYPE),
            Self::Speech => slot_type == Some(torch::TORCH_SPEECH_SYNTHESIS_MODEL_TYPE),
            Self::TextEmbedding => slot_type == Some(torch::TORCH_TEXT_EMBEDDING_MODEL_TYPE),
            Self::TextRerank => slot_type == Some(torch::TORCH_TEXT_RERANK_MODEL_TYPE),
        }
    }

    /// The `/v1/models` capability label of a model doing this work.
    fn label(self) -> &'static str {
        match self {
            Self::Image => "image_generation",
            Self::Video => "video_generation",
            Self::Transcription => "audio_transcription",
            Self::Speech => "speech_generation",
            Self::TextEmbedding => "text_embedding",
            Self::TextRerank => "rerank",
        }
    }
}

/// How long one Torch status read (handshake and slots) may take. Without an
/// earlier answer it may take as long as the two direct reads would; once the
/// session has answered, a read that takes longer than the short budget uses
/// that answer. A sidecar that can answer does so in milliseconds, and a
/// `/v1/models` listing waits on this, so the repeated budget stays short.
const TORCH_PROBE_BUDGET: super::runtime_probes::ProbeBudget = super::runtime_probes::ProbeBudget {
    first: Duration::from_secs(2 * pumas_app_manager::torch_client::API_TIMEOUT.as_secs()),
    again: Duration::from_secs(2),
};

/// Observe one compatible, ready Torch runtime without crossing a process
/// replacement. The process observation, protocol/capability handshake and
/// ready-slot check remain distinct facts, but all must describe one current
/// owned profile before admission or listing.
pub(super) async fn check_live_torch_runtime(
    state: &AppState,
    model: &ServedModelStatus,
    endpoint: &RuntimeEndpointUrl,
    work: TorchWork,
) -> Result<TorchClient, TorchLiveCheckError> {
    live_torch_slot(state, model, endpoint, work)
        .await
        .map(|(client, _)| client)
}

/// [`check_live_torch_runtime`], with the ready slot it found.
pub(super) async fn live_torch_slot(
    state: &AppState,
    model: &ServedModelStatus,
    endpoint: &RuntimeEndpointUrl,
    work: TorchWork,
) -> Result<(TorchClient, ModelSlot), TorchLiveCheckError> {
    let before = state
        .api
        .observe_owned_runtime_profile(&model.profile_id)
        .map_err(|_| TorchLiveCheckError::ProcessIdentity)?;
    if !torch_process_is_current(before.as_ref(), endpoint) {
        return Err(TorchLiveCheckError::ProcessIdentity);
    }

    let client = TorchClient::for_owned_sidecar(endpoint.as_str());
    // A sidecar busy generating may answer its status reads late or not at
    // all; that is not a lost model. The process and listener observations
    // around this read decide whether the session is gone, so a read that gets
    // no answer keeps this session's last answer. Answers (an incompatible or
    // failing handshake, a refused or unreadable slot list, a slot that is not
    // ready) are never replaced.
    let probe = async {
        if let Err(failure) = client.answer_runtime_check(work.capability()).await? {
            return Some(Err(TorchLiveCheckError::Handshake(failure)));
        }
        let Ok(mut slots) = client.answer_slots().await? else {
            return Some(Err(TorchLiveCheckError::Slots));
        };
        let this_work = |slot: &ModelSlot, state: SlotState| {
            slot.model_name == model.model_id
                && slot.state == state
                && work.supports(slot.model_type.as_deref())
        };
        Some(
            match slots
                .iter()
                .position(|slot| this_work(slot, SlotState::Ready))
            {
                Some(ready) => Ok(slots.swap_remove(ready)),
                None if slots.iter().any(|slot| this_work(slot, SlotState::Loading)) => {
                    Err(TorchLiveCheckError::ModelLoading)
                }
                None => Err(TorchLiveCheckError::ModelNotReady),
            },
        )
    };
    let (observed, provenance) = match before.as_ref() {
        Some(session) => {
            // An answer describes the model as served with these settings; a
            // reload with other settings is asked again.
            let key = super::runtime_probes::ProbeKey::new(
                &model.profile_id,
                session,
                format!(
                    "{}:{}@{}",
                    model.model_id,
                    work.label(),
                    super::runtime_probes::served_settings(model)
                ),
            );
            state
                .runtime_probes
                .torch
                .answer(key, TORCH_PROBE_BUDGET, probe)
                .await
                .ok_or(TorchLiveCheckError::Unanswered)?
        }
        // No owned session to remember answers for (only unit fixtures get
        // here; see `torch_process_is_current`): ask directly.
        None => (
            tokio::time::timeout(TORCH_PROBE_BUDGET.first, probe)
                .await
                .ok()
                .flatten()
                .ok_or(TorchLiveCheckError::Unanswered)?,
            super::runtime_probes::Provenance::Answered,
        ),
    };
    let slot = observed?;

    let after = state
        .api
        .observe_owned_runtime_profile(&model.profile_id)
        .map_err(|_| TorchLiveCheckError::ProcessIdentity)?;
    if !torch_process_is_stable(before.as_ref(), after.as_ref(), endpoint) {
        return Err(TorchLiveCheckError::ProcessIdentity);
    }
    // An answer this call did not get stands only while the session still
    // owns its listener.
    if provenance != super::runtime_probes::Provenance::Answered
        && !before.as_ref().is_some_and(|session| {
            state
                .api
                .owned_runtime_profile_has_listener(&model.profile_id, session)
                .unwrap_or(false)
        })
    {
        return Err(TorchLiveCheckError::ProcessIdentity);
    }
    Ok((client, slot))
}

/// What a ready video pipeline slot declares, observed through the same live
/// runtime check as admission.
pub(super) async fn torch_video_facts(
    state: &AppState,
    model: &ServedModelStatus,
) -> Option<pumas_app_manager::torch_client::VideoGenerationFacts> {
    let endpoint = model.endpoint_url.as_ref()?;
    // The slot the live check found (or, while the sidecar is busy, its last
    // answer), so a busy runtime keeps its declared video facts.
    live_torch_slot(state, model, endpoint, TorchWork::Video)
        .await
        .ok()?
        .1
        .generation
}

/// What a ready image slot's requests may carry besides text, observed like
/// [`torch_video_facts`]; `None` from a sidecar that does not report it.
pub(super) async fn torch_image_facts(
    state: &AppState,
    model: &ServedModelStatus,
) -> Option<pumas_app_manager::torch_client::ImageGenerationFacts> {
    let endpoint = model.endpoint_url.as_ref()?;
    live_torch_slot(state, model, endpoint, TorchWork::Image)
        .await
        .ok()?
        .1
        .image_generation
}

/// The Torch work a served library model may be doing. An audio model
/// transcribes or speaks; which one is the task its slot was loaded for.
pub(super) fn torch_works_for(model_type: Option<&str>) -> &'static [TorchWork] {
    match model_type {
        Some("audio") => &[TorchWork::Transcription, TorchWork::Speech],
        Some("video") => &[TorchWork::Video],
        Some("embedding") => &[TorchWork::TextEmbedding],
        Some("reranker") => &[TorchWork::TextRerank],
        _ => &[TorchWork::Image],
    }
}

/// The work a ready Torch slot is doing for a served model, with a client of
/// its live runtime; `None` when no candidate work is ready.
pub(super) async fn observe_torch_work(
    state: &AppState,
    model: &ServedModelStatus,
    model_type: Option<&str>,
) -> Option<(TorchWork, TorchClient)> {
    observe_torch_work_or_reason(state, model, model_type)
        .await
        .ok()
}

/// [`observe_torch_work`], or why no candidate work is ready.
async fn observe_torch_work_or_reason(
    state: &AppState,
    model: &ServedModelStatus,
    model_type: Option<&str>,
) -> Result<(TorchWork, TorchClient), &'static str> {
    let Some(endpoint) = model.endpoint_url.as_ref() else {
        return Err("the Torch runtime for this model has no endpoint");
    };
    // Each work the model's type allows is tried; the most specific reason
    // among their failures is reported.
    let mut reason = (
        0,
        "the Torch runtime for this model is not ready; serve the model again",
    );
    for work in torch_works_for(model_type) {
        match check_live_torch_runtime(state, model, endpoint, *work).await {
            Ok(client) => return Ok((*work, client)),
            Err(error) => {
                // Ranks only: among equally specific reasons the first work's
                // stands, whatever the wording.
                let candidate = torch_unready_reason(&error);
                if candidate.0 > reason.0 {
                    reason = candidate;
                }
            }
        }
    }
    Err(reason.1)
}

/// Why a request is refused when the Torch runtime did not answer its status
/// check in time.
pub(super) const TORCH_UNANSWERED: &str =
    "the Torch runtime did not answer its status check in time; it may be busy, so retry shortly";

/// Why a request for a Torch model whose slot is still loading is refused.
pub(super) const TORCH_MODEL_LOADING: &str =
    "the Torch runtime is still loading this model; retry when it is ready";

/// Why a Torch model cannot be routed, ranked by how specific the reason
/// is: a work the runtime does not offer says least about this model (another
/// work may be its own), a failure of the runtime itself says most.
fn torch_unready_reason(error: &TorchLiveCheckError) -> (u8, &'static str) {
    match error {
        TorchLiveCheckError::Handshake(TorchHandshakeFailure::Incompatible(
            TorchCompatibilityError::MissingCapability { .. },
        )) => (
            1,
            "the Torch runtime does not offer the work this model does; update the Torch runtime",
        ),
        TorchLiveCheckError::ModelNotReady => (
            2,
            "the Torch runtime has no ready slot for this model; serve the model again",
        ),
        TorchLiveCheckError::ModelLoading => (3, TORCH_MODEL_LOADING),
        TorchLiveCheckError::Unanswered => (4, TORCH_UNANSWERED),
        // Unreachable, or it refused its status check with an error status.
        TorchLiveCheckError::Handshake(TorchHandshakeFailure::Unavailable(_)) => (
            4,
            "the Torch runtime could not be reached or refused its status check; retry shortly, or serve the model again if it stopped",
        ),
        TorchLiveCheckError::Handshake(TorchHandshakeFailure::Malformed(_)) => (
            4,
            "the Torch runtime's status answer could not be read; restart its runtime profile",
        ),
        TorchLiveCheckError::Slots => (
            4,
            "the Torch runtime refused its slot list or sent one that could not be read; restart its runtime profile",
        ),
        TorchLiveCheckError::Handshake(TorchHandshakeFailure::Incompatible(_)) => (
            4,
            "the Torch runtime is not compatible with this Pumas release; update the Torch runtime",
        ),
        TorchLiveCheckError::ProcessIdentity => (
            5,
            "the Torch runtime process changed or stopped; retry shortly",
        ),
    }
}

/// OpenAI-compatible served-model listing backed by Pumas serving status, with
/// the cloud models the caller was granted.
pub async fn handle_openai_models(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let mut others: Vec<_> = match state.api.access_policy() {
        Ok(policy) => super::remote_models::granted(&state, &policy, &caller)
            .iter()
            .map(|model| super::remote_models::openai_entry(&state, model, &policy, &caller))
            .collect(),
        // The listing below fails for the same reason, and says so.
        Err(_) => Vec::new(),
    };
    match crate::request_scheduler::unloaded_models(&state, &caller).await {
        Ok(models) => others.extend(models.into_iter().map(unloaded_entry)),
        Err(error) => tracing::warn!(%error, "Models that could be loaded are not listed"),
    }
    list_models(state, caller, others).await
}

/// The list's entry for a model that is loaded when a request asks for it:
/// `Err` when it cannot be now.
fn unloaded_entry(model: UnloadedModel) -> Result<Value, Value> {
    if let Some(reason) = model.unavailable {
        return Err(json!({
            "id": model.name,
            "profiles": [model.profile_id],
            "code": ModelServeErrorCode::ModelNotExecutable,
            "reason": reason,
        }));
    }
    let mut entry = json!({
        "id": model.name,
        "object": "model",
        "created": 0,
        "owned_by": "pumas",
        "loaded": false,
        "profiles": [model.profile_id],
        "execution_location": ExecutionLocation::Local,
        "provider": super::model_operations::enum_name(&model.provider),
    });
    if let Some(context) = model.context_size {
        entry["context_length"] = json!(context);
    }
    Ok(entry)
}

/// The same list of the models profiles serve, for a connector: it can share
/// no cloud model, and whether one is there must not change its answer.
pub(crate) async fn served_model_list(state: Arc<AppState>) -> Response {
    list_models(state, Caller::owner(), Vec::new()).await
}

/// `others` holds the entries of cloud models and of models that are loaded on
/// demand: `Ok` for `data`, `Err` for `unavailable`.
async fn list_models(
    state: Arc<AppState>,
    caller: Caller,
    others: Vec<Result<Value, Value>>,
) -> Response {
    let policy = state.api.access_policy();
    match state
        .api
        .get_serving_status()
        .await
        .and_then(|response| Ok((response, policy?)))
    {
        Ok((mut response, policy)) => {
            // Discovery lists only what the caller may use.
            response
                .snapshot
                .served_models
                .retain(|model| caller.decide(&policy, &model.model_id, &[]).is_allowed());
            let mut works = std::collections::HashMap::new();
            let mut torch_unready = Vec::new();
            for model in response.snapshot.served_models.iter().filter(|model| {
                model.provider == RuntimeProviderId::Torch
                    && model.load_state == ServedModelLoadState::Loaded
            }) {
                let record = state
                    .api
                    .model_library()
                    .get_model(&model.model_id)
                    .await
                    .ok()
                    .flatten();
                let model_type = record.as_ref().map(|record| record.model_type.as_str());
                match observe_torch_work_or_reason(&state, model, model_type).await {
                    Ok((work, _)) => {
                        works.insert(model.model_id.clone(), work);
                    }
                    Err(reason) => torch_unready.push(UnroutableModel {
                        model: model.clone(),
                        reason,
                    }),
                }
            }
            let listed = partition_model_list(response.snapshot, torch_unready);
            let mut facts = model_list_facts(&state, &listed.routable).await;
            for ((model_id, _), model_facts) in &mut facts {
                model_facts.narrow(|names| caller.decide(&policy, model_id, names).is_allowed());
            }
            model_list_response(listed, &works, &facts, others)
        }
        Err(error) => openai_public_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            PublicError::from(&error),
        ),
    }
}

/// A loaded model the gateway cannot route to now, and why.
struct UnroutableModel {
    model: ServedModelStatus,
    reason: &'static str,
}

/// Why a router profile's models cannot be routed now, when they cannot.
fn router_unroutable_reason(
    profiles: &[pumas_library::models::RouterProfileSyncStatus],
    id: &pumas_library::models::RuntimeProfileId,
) -> Option<&'static str> {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let profile = profiles.iter().find(|profile| &profile.profile_id == id)?;
    match (profile.observation_state, profile.catalog_state) {
        (_, RouterCatalogState::Uncertain) => Some(
            "the llama.cpp router's model state is uncertain; stop and restart its runtime profile",
        ),
        (RouterObservationState::Current, _) => None,
        (RouterObservationState::Connecting, _) => {
            Some("the llama.cpp router's model observation is connecting; retry shortly")
        }
        (RouterObservationState::Unavailable, _) => Some(
            "the llama.cpp router's model observation is unavailable; retry after it reconnects",
        ),
    }
}

#[cfg(test)]
fn openai_models_snapshot_response(snapshot: ServingStatusSnapshot) -> Response {
    model_list_response(
        partition_model_list(snapshot, Vec::new()),
        &std::collections::HashMap::new(),
        &std::collections::HashMap::new(),
        Vec::new(),
    )
}

/// Loaded models split by whether a request can be routed to them now.
struct ModelListPartition {
    routable: Vec<ServedModelStatus>,
    unroutable: Vec<UnroutableModel>,
    /// A router observation is reconnecting (not merely uncertain).
    router_reconnecting: bool,
}

fn partition_model_list(
    snapshot: ServingStatusSnapshot,
    torch_unready: Vec<UnroutableModel>,
) -> ModelListPartition {
    let mut unroutable = torch_unready;
    let mut routable = Vec::new();
    for model in snapshot.served_models {
        if model.load_state != ServedModelLoadState::Loaded
            || unroutable.iter().any(|unready| {
                unready.model.model_id == model.model_id
                    && unready.model.profile_id == model.profile_id
            })
        {
            continue;
        }
        match router_unroutable_reason(&snapshot.router_profiles, &model.profile_id) {
            Some(reason) => unroutable.push(UnroutableModel { model, reason }),
            None => routable.push(model),
        }
    }
    // An uncertain catalog needs a restart, not a retry; it is reported in
    // `unavailable` (its observation is published as unavailable).
    let router_reconnecting = snapshot.router_profiles.iter().any(|profile| {
        profile.observation_state != pumas_library::models::RouterObservationState::Current
            && profile.catalog_state != pumas_library::models::RouterCatalogState::Uncertain
    });
    ModelListPartition {
        routable,
        unroutable,
        router_reconnecting,
    }
}

/// What `/v1/models` reports about a routable model beyond its ID, read from
/// the provider registry and the runtime's state; each part is `None` or
/// empty when unknown.
#[derive(Debug, Default, Clone)]
struct ModelListFacts {
    /// The runtime serving the model, as its provider behaviour names it.
    engine_name: Option<String>,
    /// The installed runtime version the serving instance was launched from.
    engine_version: Option<String>,
    /// The model's capabilities that are available now.
    available: Vec<Capability>,
    /// Where the model runs (`cpu` or a GPU kind); see `served_device`.
    device: Option<&'static str>,
    /// The caller may not use everything the model does, so only `available`
    /// names its work.
    narrowed: bool,
    /// Of `available`, what the caller may use only as a model operation:
    /// the OpenAI route that also runs it asks for more.
    not_by_endpoint: Vec<Capability>,
}

impl ModelListFacts {
    /// Keep only the capabilities whose names the caller is `allowed`.
    fn narrow(&mut self, allowed: impl Fn(&[OperationName]) -> bool) {
        let may_use = |capability: &Capability| allowed(&access::capability_names(*capability));
        // Judged over every capability, not only those available now.
        self.narrowed = !Capability::ALL.iter().all(may_use);
        self.available.retain(may_use);
        self.not_by_endpoint = self
            .available
            .iter()
            .copied()
            .filter(|capability| !allowed(&access::route_names(*capability)))
            .collect();
    }

    /// The OpenAI endpoint the caller can reach the capability through.
    fn endpoint_name(&self, capability: Capability) -> Option<&'static str> {
        openai_endpoint_name(capability).filter(|_| !self.not_by_endpoint.contains(&capability))
    }
}

/// Facts keyed by library model ID and profile.
type ModelListFactsByServing = std::collections::HashMap<(String, String), ModelListFacts>;

async fn model_list_facts(
    state: &AppState,
    models: &[ServedModelStatus],
) -> ModelListFactsByServing {
    let versions: std::collections::HashMap<_, _> = state
        .api
        .get_runtime_profiles_snapshot()
        .await
        .map(|response| response.snapshot.statuses)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|status| Some((status.profile_id, status.runtime_version?)))
        .collect();
    // Models are described at once, so the list waits for the slowest one.
    // No shorter deadline is laid over a model's own: each runtime probe is
    // bounded by its budget and then answered from the session's last answer
    // (`runtime_probes`), which a shorter cut would discard, so a busy
    // runtime would lose its capabilities on every poll.
    let gpu_kinds = llama_cpp_gpu_kinds_by_profile(state, models, &versions).await;
    let described = futures::future::join_all(
        models
            .iter()
            .map(|model| super::model_operations::descriptors(state, model)),
    )
    .await;
    models
        .iter()
        .zip(described)
        .map(|(model, descriptors)| {
            (
                (model.model_id.clone(), model.profile_id.as_str().to_owned()),
                model_list_facts_for(
                    &state.provider_registry,
                    &versions,
                    model,
                    descriptors,
                    gpu_kinds.get(&model.profile_id),
                ),
            )
        })
        .collect()
}

/// One served model's facts: the engine its provider behaviour names, the
/// version its profile's running instance launched from, and the
/// capabilities its descriptors report available.
fn model_list_facts_for(
    registry: &ProviderRegistry,
    versions: &std::collections::HashMap<pumas_library::models::RuntimeProfileId, String>,
    model: &ServedModelStatus,
    descriptors: Vec<crate::contract::model_operations::CapabilityDescriptor>,
    runtime_gpu_kinds: Option<&std::collections::BTreeSet<&'static str>>,
) -> ModelListFacts {
    let behavior = registry.get(model.provider);
    let engine_name = behavior
        .map(|behavior| behavior.display_name.clone())
        .filter(|name| !name.is_empty());
    let version = versions.get(&model.profile_id);
    // A Tier 1 server computes on the device its installed build declares.
    let build_device = behavior
        .and_then(|behavior| behavior.openai_server.as_ref())
        .zip(version)
        .and_then(|(spec, version)| spec.build_of_tag(version))
        .map(|build| build.device.as_str());
    ModelListFacts {
        engine_version: engine_name.as_ref().and(version.cloned()),
        engine_name,
        available: descriptors
            .into_iter()
            .filter(|descriptor| matches!(descriptor.availability, Availability::Available))
            .map(|descriptor| descriptor.capability)
            .collect(),
        device: build_device
            .or_else(|| super::served_device::served_model_device(model, runtime_gpu_kinds)),
        narrowed: false,
        not_by_endpoint: Vec::new(),
    }
}

/// The GPU backends each llama.cpp profile's running runtime build carries,
/// read from the version it launched; a profile whose version or directory
/// is unknown is left out.
async fn llama_cpp_gpu_kinds_by_profile(
    state: &AppState,
    models: &[ServedModelStatus],
    versions: &std::collections::HashMap<pumas_library::models::RuntimeProfileId, String>,
) -> std::collections::HashMap<
    pumas_library::models::RuntimeProfileId,
    std::collections::BTreeSet<&'static str>,
> {
    let mut dirs = Vec::new();
    if models
        .iter()
        .any(|model| model.provider == RuntimeProviderId::LlamaCpp)
    {
        if let Some(manager) = super::get_version_manager(state, "llama-cpp").await {
            for model in models {
                if model.provider != RuntimeProviderId::LlamaCpp
                    || dirs.iter().any(|(profile, _)| profile == &model.profile_id)
                {
                    continue;
                }
                let Some(version) = versions.get(&model.profile_id) else {
                    continue;
                };
                if let Ok(dir) = manager.version_path(version) {
                    dirs.push((model.profile_id.clone(), dir));
                }
            }
        }
    }
    if dirs.is_empty() {
        return std::collections::HashMap::new();
    }
    tokio::task::spawn_blocking(move || {
        dirs.into_iter()
            .filter(|(_, dir)| dir.is_dir())
            .map(|(profile, dir)| {
                let kinds =
                    pumas_app_manager::version_manager::llama_cpp_runtime_gpu_backends(&dir);
                (profile, kinds)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// The model list, labelling each Torch model with the work it was observed
/// to do (image generation when unobserved).
///
/// `data` lists only models a request can be routed to now, as before, so an
/// OpenAI client never selects a model that would be refused. A loaded model
/// that cannot be routed now (its llama.cpp router's observation is not
/// current, or its Torch runtime is not ready) is listed in the additive
/// `unavailable` array with the reason instead. Only when no model can be
/// listed and a router observation is reconnecting is the whole list refused,
/// with `Retry-After`, so a client that reads only `data` retries rather than
/// taking the list as empty.
fn model_list_response(
    listed: ModelListPartition,
    torch_works: &std::collections::HashMap<String, TorchWork>,
    facts: &ModelListFactsByServing,
    mut others: Vec<Result<Value, Value>>,
) -> Response {
    let ModelListPartition {
        routable,
        mut unroutable,
        router_reconnecting,
    } = listed;
    // A request takes a served model before another of the same name, so the
    // name is listed for that one only.
    let served = || {
        routable
            .iter()
            .chain(unroutable.iter().map(|item| &item.model))
    };
    others.retain(|entry| {
        let (Ok(entry) | Err(entry)) = entry;
        let id = entry["id"].as_str();
        !served().any(|model| id == Some(&model.model_id) || id == model.model_alias.as_deref())
    });
    if routable.is_empty() && !others.iter().any(Result::is_ok) && router_reconnecting {
        return router_observation_unavailable(
            "Managed router model discovery is unavailable; retry after observation reconnects",
        );
    }
    let mut data = openai_model_entries(
        routable,
        |model| model,
        |model, profile| {
            let work = torch_works.get(&model.model_id).copied();
            let model_facts = facts.get(&(model.model_id.clone(), profile.clone()));
            let location = super::remote_models::execution_location(&model);
            let provider = super::model_operations::enum_name(&model.provider);
            let mut entry = openai_model_entry_with(model, work, model_facts);
            entry["profiles"] = json!([profile]);
            entry["execution_location"] = json!(location);
            entry["provider"] = json!(provider);
            entry
        },
    );
    let mut unavailable = Vec::new();
    for model in others {
        match model {
            Ok(entry) => data.push(entry),
            Err(entry) => unavailable.push(entry),
        }
    }
    let by_id = |entries: &mut Vec<Value>| {
        entries.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    };
    by_id(&mut data);
    let mut list = json!({
        "object": "list",
        "data": data
    });
    if !unroutable.is_empty() || !unavailable.is_empty() {
        // One entry per ID and profile: each serving has its own reason (one
        // may need a restart, another only a retry).
        unroutable.sort_by(|left, right| {
            openai_model_id(&left.model)
                .cmp(openai_model_id(&right.model))
                .then_with(|| {
                    left.model
                        .profile_id
                        .as_str()
                        .cmp(right.model.profile_id.as_str())
                })
        });
        unroutable.dedup_by(|right, left| {
            openai_model_id(&left.model) == openai_model_id(&right.model)
                && left.model.profile_id == right.model.profile_id
        });
        unavailable.extend(unroutable.iter().map(|unroutable| {
            json!({
                "id": openai_model_id(&unroutable.model),
                "profiles": [unroutable.model.profile_id.as_str()],
                "code": ModelServeErrorCode::EndpointUnavailable,
                "reason": unroutable.reason,
            })
        }));
        by_id(&mut unavailable);
        list["unavailable"] = Value::Array(unavailable);
    }
    Json(list).into_response()
}

/// One entry per OpenAI model ID, sorted. OpenAI model IDs are unique: an
/// alias served by several profiles appears once, with every profile listed;
/// typed callers select one with `profile`. `entry` builds the entry from
/// the first item of an ID (by profile) and its profile.
fn openai_model_entries<T>(
    mut items: Vec<T>,
    model: impl Fn(&T) -> &ServedModelStatus,
    mut entry: impl FnMut(T, String) -> Value,
) -> Vec<Value> {
    items.sort_by(|left, right| {
        let (left, right) = (model(left), model(right));
        openai_model_id(left)
            .cmp(openai_model_id(right))
            .then_with(|| left.profile_id.as_str().cmp(right.profile_id.as_str()))
    });
    let mut entries: Vec<Value> = Vec::new();
    for item in items {
        let profile = model(&item).profile_id.as_str().to_owned();
        match entries.last_mut() {
            Some(last) if last["id"] == openai_model_id(model(&item)) => {
                let other = entry(item, profile.clone());
                keep_facts_every_profile_shares(last, &other);
                if let Some(profiles) = last["profiles"].as_array_mut() {
                    profiles.push(json!(profile));
                }
            }
            _ => entries.push(entry(item, profile)),
        }
    }
    entries
}

/// One entry lists an ID served by several profiles; it states only what is
/// true of all of them. An `engine` version, `context_length`, `device` or
/// `engine` that differs is omitted, and `capabilities` and `operations` keep only the
/// names every profile has (the field is omitted when none is shared).
fn keep_facts_every_profile_shares(entry: &mut Value, other: &Value) {
    let Some(entry) = entry.as_object_mut() else {
        return;
    };
    if entry.get("engine").map(|engine| &engine["name"])
        != other.get("engine").map(|engine| &engine["name"])
    {
        entry.remove("engine");
    } else if let Some(engine) = entry.get_mut("engine").and_then(Value::as_object_mut) {
        if engine.get("version") != other["engine"].get("version") {
            engine.remove("version");
        }
    }
    for key in [
        "context_length",
        "device",
        "tool_calls",
        "reasoning",
        "execution_location",
        "provider",
    ] {
        if entry.get(key) != other.get(key) {
            entry.remove(key);
        }
    }
    for key in ["capabilities", "operations"] {
        let shared: Vec<Value> = match (entry.get(key), other.get(key)) {
            (Some(Value::Array(mine)), Some(Value::Array(theirs))) => mine
                .iter()
                .filter(|name| theirs.contains(name))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if shared.is_empty() {
            entry.remove(key);
        } else {
            entry.insert(key.to_owned(), Value::Array(shared));
        }
    }
}

/// Typed correlation/admission bookkeeping, without a second transport owner.
pub(super) struct OperationAdmission<'a> {
    pub marker: &'a AtomicBool,
    pub expected: &'a ServedModelStatus,
    pub cancellation: &'a Mutex<Option<GenerationCancellation>>,
    /// Non-text input modalities the request carries; each must be live in
    /// the selected session (ADR 0005).
    pub media: Vec<super::model_operations::types::Modality>,
    /// The names the operation can be granted by.
    pub operation: &'a [OperationName],
    /// The picture a Torch image request edits; `None` makes one from text.
    pub image_edit: Option<pumas_app_manager::torch_client::TorchImageEdit>,
    /// The steps and guidance a Torch image request states.
    pub image_sampling: pumas_app_manager::TorchImageSampling,
}

/// OpenAI-compatible proxy for served models.
pub async fn handle_openai_proxy(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    path: axum::extract::OriginalUri,
    disconnect: Option<Extension<RequestDisconnect>>,
    body_bytes: Bytes,
) -> Response {
    let request_path = path.path();
    let Some(policy) = openai_gateway_policy_for_path(request_path) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            format!("unsupported OpenAI-compatible endpoint: {request_path}"),
        );
    };
    if body_bytes.len() > policy.max_request_body_bytes {
        return openai_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "{request_path} request body exceeds {} bytes",
                policy.max_request_body_bytes
            ),
        );
    }
    // The body is decoded once, at this HTTP boundary, by the JSON extractor
    // axum's routes use; the lane below receives the decoded value. The
    // provider's own contract validates the OpenAI fields it proxies.
    let body = match Json::<Value>::from_bytes(&body_bytes) {
        Ok(Json(body)) => body,
        Err(rejection) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                format!("request body must be valid JSON: {}", rejection.body_text()),
            );
        }
    };
    dispatch_openai(state, &caller, path, disconnect, body, None, None).await
}

/// The typed operation lane shares routing, adapters and transport custody.
/// Its marker records possible provider execution, never idempotency.
pub(super) async fn dispatch_openai(
    state: Arc<AppState>,
    caller: &Caller,
    path: axum::extract::OriginalUri,
    disconnect: Option<Extension<RequestDisconnect>>,
    body: Value,
    profile: Option<&str>,
    admission: Option<&OperationAdmission<'_>>,
) -> Response {
    let request_path = path.path();
    let Some(policy) = openai_gateway_policy_for_path(request_path) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            format!("unsupported OpenAI-compatible endpoint: {request_path}"),
        );
    };
    let endpoint_names;
    let operation = match admission {
        Some(context) => context.operation,
        None => {
            endpoint_names = endpoint_operation_names(policy.endpoint);
            &endpoint_names
        }
    };
    let access = AccessTo { caller, operation };

    if policy.endpoint == OpenAiGatewayEndpoint::ImagesGenerations {
        // A model that does not generate images is refused for that reason
        // before the request's fields are checked against the image contract.
        if let Some(model) = body.get("model").and_then(Value::as_str) {
            // A cloud provider has an image contract of its own.
            if state.remote_providers.split_model_id(model).is_some() {
                if let Ok(OpenAiServedModelLookup::Remote(model)) =
                    find_selected_served_model(&state, access, model, profile).await
                {
                    let endpoint = policy.endpoint;
                    return remote_answer(&state, access, endpoint, &model, disconnect, body).await;
                }
            }
            if let Some(served) =
                served_model_that_makes_no_images(&state, access, model, profile).await
            {
                return images_unsupported_by(&state, access, model, &served).await;
            }
        }
        let request = match super::openai_gateway_images::parse(&body) {
            Ok(request) => request,
            Err(message) => {
                return super::openai_gateway_images::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    &message,
                );
            }
        };
        return handle_image_generation(&state, access, disconnect, request, profile, admission)
            .await;
    }

    let Some(requested_model) = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "request body must include a string model field",
        );
    };

    let endpoint = Some(policy.endpoint);
    let model = requested_model.as_str();
    let served = match served_model_for(&state, access, model, profile, endpoint, admission).await {
        Ok(OpenAiServedModelLookup::Found(model)) => model,
        Ok(OpenAiServedModelLookup::Refused(refusal)) => {
            return schedule_refusal(request_path, refusal);
        }
        Ok(OpenAiServedModelLookup::NotFound) => {
            return openai_error_response(
                StatusCode::NOT_FOUND,
                format!("model is not served: {}", requested_model.as_str()),
            );
        }
        Ok(OpenAiServedModelLookup::Unavailable(target)) => {
            return unroutable_target_response(target);
        }
        Ok(OpenAiServedModelLookup::Denied(denial)) => {
            return access::denied(request_path, &denial.reason);
        }
        Ok(OpenAiServedModelLookup::Remote(model)) if admission.is_none() => {
            let endpoint = policy.endpoint;
            return remote_answer(&state, access, endpoint, &model, disconnect, body).await;
        }
        Ok(OpenAiServedModelLookup::Remote(_)) => return now_a_cloud_model(),
        Ok(OpenAiServedModelLookup::Ambiguous { code, message }) => {
            return openai_error_response_with_code(StatusCode::CONFLICT, code, message);
        }
        Err(error) => {
            return openai_public_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                PublicError::from(&error),
            );
        }
    };

    if admission.is_some_and(|context| {
        !same_selection(&served, context.expected)
            || (!context.media.is_empty() && served.loaded_at != context.expected.loaded_at)
    }) {
        return openai_public_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            PublicError::unavailable_because(
                "The served model changed after this operation was admitted; read its capabilities again before retrying.",
            ),
        );
    }

    if !provider_supports_openai_gateway_endpoint(
        served.provider,
        policy.endpoint,
        &state.provider_registry,
    ) {
        return openai_error_response_with_code(
            StatusCode::BAD_REQUEST,
            ModelServeErrorCode::EndpointUnavailable,
            format!(
                "provider {:?} does not support {request_path}",
                served.provider
            ),
        );
    }

    let engine = EngineWatch::new(&state, &served);
    let response = dispatch_served(
        state,
        access,
        served,
        requested_model,
        policy,
        path,
        disconnect,
        body,
        profile,
        admission,
    )
    .await;
    engine.explain_response(response).await
}

/// Run a request on the served model it selected.
#[allow(clippy::too_many_arguments)]
async fn dispatch_served(
    state: Arc<AppState>,
    access: AccessTo<'_>,
    served: Box<ServedModelStatus>,
    requested_model: String,
    policy: OpenAiGatewayEndpointPolicy,
    path: axum::extract::OriginalUri,
    disconnect: Option<Extension<RequestDisconnect>>,
    mut body: Value,
    profile: Option<&str>,
    admission: Option<&OperationAdmission<'_>>,
) -> Response {
    let caller = access.caller;
    if served.provider == RuntimeProviderId::Torch
        && matches!(
            policy.endpoint,
            OpenAiGatewayEndpoint::Embeddings | OpenAiGatewayEndpoint::Rerank
        )
    {
        return super::openai_gateway_torch_text::handle_torch_text(
            &state,
            &served,
            requested_model.as_str(),
            policy.endpoint,
            body,
            caller,
        )
        .await;
    }

    if served.provider == RuntimeProviderId::OnnxRuntime {
        return handle_onnx_request(
            &state,
            &served,
            requested_model.as_str(),
            policy.endpoint,
            body,
            caller,
            admission.map(|context| context.marker),
        )
        .await;
    }

    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return openai_error_response(
            StatusCode::BAD_GATEWAY,
            "served model does not have a provider endpoint",
        );
    };

    // The provider answers with its own name for the model (which may differ
    // from the ID it was sent); the client gets back the ID it asked for, as
    // OpenAI-compatible servers echo it (see `openai_gateway_model_echo`).
    // A typed operation (`admission`) reads the provider's own answer, whose
    // `model` it checks against the served model, so it is left as is.
    let echo_model = admission.is_none().then(|| requested_model.clone());
    if let Some(object) = body.as_object_mut() {
        object.insert(
            "model".to_string(),
            Value::String(provider_request_model_id(&served, &state.provider_registry)),
        );
    }

    if let Err(error) = apply_saved_settings(&state, &served, policy.endpoint, &mut body).await {
        let status = match error {
            pumas_library::PumasError::InvalidParams { .. } => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        return openai_public_error_response(status, PublicError::from(&error));
    }

    let target_url = format!("{}{}", endpoint.as_str().trim_end_matches('/'), path.path());
    let mut lifetime = if policy.generation {
        let permit = match gateway_stream::try_admit(
            gateway_stream::Runs::Here,
            state.request_scheduler.is_on(),
        ) {
            Ok(permit) => permit,
            Err(()) => return generation_capacity_occupied(),
        };
        let session_stop = match generation_session_stop(&state, &served).await {
            Ok(stop) => stop,
            Err(()) => {
                return openai_public_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    PublicError::unavailable_because(
                        "The serving session for this model is stopping or no longer current.",
                    ),
                )
            }
        };
        Some(GenerationTransport {
            disconnect: disconnect.map(|Extension(signal)| signal),
            shutdown: state.shutdown_request.clone(),
            session_stop,
            engine: Some(EngineWatch::new(&state, &served)),
            _permit: permit,
        })
    } else {
        None
    };
    if let (Some(context), Some(lifetime)) = (admission, lifetime.as_ref()) {
        *context
            .cancellation
            .lock()
            .expect("request-local cancellation mutex") = Some(lifetime.cancellation());
    }
    if let Some(media) = admission
        .map(|context| context.media.as_slice())
        .filter(|media| !media.is_empty())
    {
        let guard = async {
            if !super::model_operations::vision::media_ready(&state, &served, media).await {
                return false;
            }
            // Profile changes and fresh selection are checked after the probe,
            // which can await a slow response. External endpoints do not confer
            // an owned session identity or immutable artifact attestation.
            if !super::model_operations::vision::supported_profile(&state, &served).await {
                return false;
            }
            matches!(find_selected_served_model(&state, access, requested_model.as_str(), profile).await,
                Ok(OpenAiServedModelLookup::Found(fresh))
                    if same_selection(&fresh, &served) && fresh.loaded_at == served.loaded_at)
        };
        // Generation routes (image-to-text) race the probe against their
        // lifetime. Embedding routes have no generation lifetime; the probe is
        // bounded on its own, so it runs directly rather than refusing.
        let ready = match lifetime.as_mut() {
            Some(lifetime) => tokio::select! {
                biased;
                () = lifetime.cancelled() => false,
                ready = guard => ready,
            },
            None => guard.await,
        };
        if !ready {
            let names = media
                .iter()
                .filter_map(|m| serde_json::to_value(m).ok()?.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
                .join(" and ");
            let requirement = if served.provider == RuntimeProviderId::Basalt {
                "The selected Basalt model must report that image input is available"
            } else {
                "The selected llama.cpp profile must be enabled with the model's projector loaded"
            };
            return openai_public_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                PublicError {
                    message: std::borrow::Cow::Owned(format!(
                        "{names} input for the selected model is unavailable. {requirement}."
                    )),
                    ..PublicError::unavailable()
                },
            );
        }
    }
    // Its router would load it again for a request that the unload does not wait for.
    let mut is_awaited = false;
    access.caller.record(|record| {
        is_awaited = (state.request_scheduler).has_let_on(record.slot(), &served);
    });
    if !is_awaited && (state.api).is_serving_unload(&served.model_id, &served.profile_id) {
        return unroutable_target_response(UnroutableTarget {
            reason: "the model is being unloaded; retry the request",
            retryable: true,
        });
    }
    let streaming = policy.generation && body.get("stream").and_then(Value::as_bool) == Some(true);
    // Generation routes use the shared duration-unbounded transport without
    // any per-request total/read/idle deadline; non-generation routes keep
    // their independently bounded budget on the gateway client.
    let send = if policy.generation {
        generation_http_client()
            .for_url(&target_url)
            .post(&target_url)
            .json(&body)
            .send()
    } else if admission.is_some() {
        // Typed operations never redirect or replay. Embeddings retain their
        // pre-existing bounded non-generation policy on this same client.
        generation_http_client()
            .for_url(&target_url)
            .post(&target_url)
            .timeout(
                policy
                    .request_timeout
                    .expect("non-generation policy is bounded"),
            )
            .json(&body)
            .send()
    } else {
        let Some(bounded) = policy.request_timeout else {
            return openai_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "non-generation gateway route is missing its bounded policy",
            );
        };
        state
            .gateway_http_client
            .for_url(&target_url)
            .post(&target_url)
            .timeout(bounded)
            .json(&body)
            .send()
    };
    let send = async {
        if let Some(marker) = admission {
            marker.marker.store(true, Ordering::Release);
        }
        caller.record(RequestRecord::sent);
        send.await
    };
    let response = match lifetime.as_mut() {
        Some(lifetime) => tokio::select! {
            biased;
            () = lifetime.cancelled() => return generation_cancelled(caller),
            response = send => response,
        },
        None => send.await,
    };
    match response {
        Ok(response) if streaming && response.status().is_success() => {
            let is_sse = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
                });
            if !is_sse {
                return openai_public_error_response(
                    StatusCode::BAD_GATEWAY,
                    PublicError::unavailable_because(
                        "The provider answered a streaming request without an event stream.",
                    ),
                );
            }
            gateway_stream::progressive_response(
                response,
                lifetime.expect("generation owns transport"),
                OPENAI_GATEWAY_RESPONSE_BYTES,
                echo_model.map(super::openai_gateway_model_echo::SseModelEcho::new),
                caller.clone(),
            )
        }
        Ok(response) => match lifetime.as_mut() {
            Some(lifetime) => tokio::select! {
                biased;
                () = lifetime.cancelled() => generation_cancelled(caller),
                response = proxy_response(response, echo_model.as_deref(), caller) => response,
            },
            None => proxy_response(response, echo_model.as_deref(), caller).await,
        },
        Err(error) => {
            // A provider that was never reached did not run the request.
            if !error.is_connect() {
                caller.record(RequestRecord::result_unknown);
            }
            openai_public_error_response(
                StatusCode::BAD_GATEWAY,
                PublicError::unavailable_because(provider_send_failure(&error)),
            )
        }
    }
}

/// The caller left, or the model's session or Pumas stopped.
fn generation_cancelled(caller: &Caller) -> Response {
    caller.record(RequestRecord::stopped);
    openai_public_error_response(
        StatusCode::BAD_GATEWAY,
        PublicError::unavailable_because(GENERATION_CANCELLED),
    )
}

/// Tell an unreachable provider from a slow one; the URL is not repeated.
fn provider_send_failure(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "The provider did not answer within the request time limit.".into()
    } else if error.is_connect() {
        "Could not connect to the provider at the served model's endpoint.".into()
    } else if error.is_redirect() {
        "The provider answered with a redirect, which Pumas does not follow.".into()
    } else {
        "The request to the provider failed before a response arrived.".into()
    }
}

pub(super) fn same_selection(actual: &ServedModelStatus, expected: &ServedModelStatus) -> bool {
    actual.model_id == expected.model_id
        && actual.profile_id == expected.profile_id
        && actual.provider == expected.provider
        && actual.endpoint_url == expected.endpoint_url
        && actual.model_alias == expected.model_alias
        && actual.load_state == expected.load_state
}

/// Read-only qualification used by typed discovery and the generation owner.
pub(super) async fn generation_session_stop(
    state: &AppState,
    served: &ServedModelStatus,
) -> Result<Option<tokio::sync::watch::Receiver<bool>>, ()> {
    let endpoint = served.endpoint_url.as_ref().ok_or(())?;
    match state
        .api
        .observe_owned_runtime_profile(&served.profile_id)
        .map_err(|_| ())?
    {
        Some(observation) if &observation.endpoint_url == endpoint => state
            .api
            .bind_owned_runtime_transport_stop(&served.profile_id, &observation)
            .map(Some)
            .map_err(|_| ()),
        None => {
            let snapshot = state
                .api
                .get_runtime_profiles_snapshot()
                .await
                .map_err(|_| ())?;
            let external = snapshot.snapshot.profiles.iter().any(|profile| {
                profile.profile_id == served.profile_id
                    && profile.provider == served.provider
                    && profile.management_mode
                        == pumas_library::models::RuntimeManagementMode::External
                    && profile.enabled
                    && profile.endpoint_url.as_ref() == Some(endpoint)
            });
            if external {
                Ok(None)
            } else {
                Err(())
            }
        }
        Some(_) => Err(()),
    }
}

/// Route an image generation through the Torch provider adapter.
///
/// Keeps gateway routing, model lookup, body limits and disconnect
/// propagation; the adapter owns the private sidecar boundary and this
/// projects its typed result into the public response shape.
async fn handle_image_generation(
    state: &Arc<AppState>,
    access: AccessTo<'_>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: super::openai_gateway_images::PublicImageGenerationRequest,
    profile: Option<&str>,
    admission: Option<&OperationAdmission<'_>>,
) -> Response {
    let endpoint = Some(OpenAiGatewayEndpoint::ImagesGenerations);
    let served =
        match served_model_for(state, access, &request.model, profile, endpoint, admission).await {
            Ok(OpenAiServedModelLookup::Found(model)) => model,
            Ok(OpenAiServedModelLookup::Refused(refusal)) => {
                return schedule_refusal("/v1/images/generations", refusal);
            }
            Ok(OpenAiServedModelLookup::NotFound) => {
                return openai_error_response(
                    StatusCode::NOT_FOUND,
                    format!("model is not served: {}", request.model.as_str()),
                );
            }
            Ok(OpenAiServedModelLookup::Unavailable(target)) => {
                return unroutable_target_response(target);
            }
            Ok(OpenAiServedModelLookup::Denied(denial)) => {
                return access::denied("/v1/images/generations", &denial.reason);
            }
            Ok(OpenAiServedModelLookup::Remote(_)) => return now_a_cloud_model(),
            Ok(OpenAiServedModelLookup::Ambiguous { code, message }) => {
                return openai_error_response_with_code(StatusCode::CONFLICT, code, message);
            }
            Err(error) => {
                return openai_public_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    PublicError::from(&error),
                );
            }
        };

    if !generates_images(&served, &state.provider_registry) {
        return images_unsupported_by(state, access, request.model.as_str(), &served).await;
    }

    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return openai_error_response(
            StatusCode::BAD_GATEWAY,
            "served model does not have a provider endpoint",
        );
    };
    debug_assert_eq!(request.n, 1);
    debug_assert_eq!(request.response_format, "b64_json");
    // Image generation served requests before it took saved settings; an
    // unreadable record leaves the request unchanged, as for llama.cpp.
    let saved = match state
        .api
        .get_applied_inference_settings(&served.model_id)
        .await
    {
        Ok(saved) => saved,
        Err(error) => {
            tracing::warn!("Sending no saved settings for {}: {error}", served.model_id);
            Vec::new()
        }
    };
    let stated = admission.map_or_else(Default::default, |context| context.image_sampling);
    let (seed, sampling) = super::openai_gateway_images::sampling(request.seed, stated, &saved);

    // Recheck process identity, protocol/capability and the ready image slot
    // immediately before admission. Endpoint equality alone is insufficient:
    // the same URL may belong to a replacement process.
    let (torch_client, slot) = match live_torch_slot(state, &served, endpoint, TorchWork::Image)
        .await
    {
        Ok(found) => found,
        Err(TorchLiveCheckError::ProcessIdentity) => {
            return openai_error_response_with_code(
                StatusCode::SERVICE_UNAVAILABLE,
                ModelServeErrorCode::EndpointUnavailable,
                "Torch process ownership changed before admission; retry the request",
            );
        }
        Err(TorchLiveCheckError::Handshake(TorchHandshakeFailure::Unavailable(_)))
        | Err(TorchLiveCheckError::Unanswered) => {
            return super::openai_gateway_images::provider_error(&TorchImageError::Transport);
        }
        Err(TorchLiveCheckError::Handshake(TorchHandshakeFailure::Malformed(_)))
        | Err(TorchLiveCheckError::Slots) => {
            return super::openai_gateway_images::provider_error(
                &TorchImageError::InvalidBackendResult,
            );
        }
        Err(TorchLiveCheckError::Handshake(TorchHandshakeFailure::Incompatible(
            TorchCompatibilityError::MissingCapability { .. },
        ))) => {
            return super::openai_gateway_images::provider_error(
                &TorchImageError::UnsupportedModel,
            );
        }
        Err(TorchLiveCheckError::Handshake(TorchHandshakeFailure::Incompatible(_))) => {
            return super::openai_gateway_images::provider_error(&TorchImageError::BackendFailure);
        }
        // The same `model_unavailable` code as an unready slot, with the
        // reason that retrying can help.
        Err(TorchLiveCheckError::ModelLoading) => {
            return super::openai_gateway_images::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "model_unavailable",
                TORCH_MODEL_LOADING,
            );
        }
        Err(TorchLiveCheckError::ModelNotReady) => {
            return super::openai_gateway_images::provider_error(
                &TorchImageError::ModelUnavailable,
            );
        }
    };
    let edit = admission.and_then(|context| context.image_edit.clone());
    if let Some(reason) =
        super::model_operations::torch_image::refusal(slot.image_generation.as_ref(), edit.as_ref())
    {
        return super::openai_gateway_images::error(
            StatusCode::BAD_REQUEST,
            "unsupported_input",
            reason,
        );
    }
    // A sidecar from before image sampling refuses the fields: say so,
    // rather than let it fail the request without a reason.
    if !sampling.is_empty() {
        match torch_client.handshake().await {
            Ok(handshake)
                if handshake.has_capability(pumas_app_manager::TORCH_IMAGE_SAMPLING_CAPABILITY) => {
            }
            Ok(_) => return super::openai_gateway_images::sampling_not_taken_by_runtime(),
            Err(_) => {
                return super::openai_gateway_images::provider_error(&TorchImageError::Transport)
            }
        }
    }
    // Bind admission to the current process/profile identity: when serving
    // state moved to another endpoint while we handshook, the observation is
    // stale and the request is not admitted against the old process.
    match find_selected_served_model(state, access, request.model.as_str(), profile).await {
        Ok(OpenAiServedModelLookup::Found(fresh))
            if fresh.endpoint_url.as_ref() == Some(endpoint)
                && admission.is_none_or(|context| same_selection(&fresh, context.expected)) => {}
        Ok(_) => {
            return openai_error_response_with_code(
                StatusCode::SERVICE_UNAVAILABLE,
                ModelServeErrorCode::EndpointUnavailable,
                "Torch process ownership changed before admission; retry the request",
            );
        }
        Err(error) => {
            return openai_public_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                PublicError::from(&error),
            );
        }
    }

    // Dropping the call drops the sidecar request at a denoising checkpoint,
    // which requests cancellation without proving that sidecar work stopped: when
    // the caller leaves, and when the owner stops the model. A lost
    // transport before a terminal result is an unknown outcome and is never
    // replayed here.
    if let Some(marker) = admission {
        marker.marker.store(true, Ordering::Release);
    }
    access.caller.record(RequestRecord::sent);
    let engine = EngineWatch::new(state, &served);
    let image = TorchImageRequest {
        model_id: provider_request_model_id(&served, &state.provider_registry),
        prompt: request.prompt,
        width: request.width,
        height: request.height,
        seed,
        sampling,
        edit,
    };
    let made = tokio::select! {
        biased;
        () = async { match disconnect { Some(Extension(signal)) => signal.disconnected().await, None => std::future::pending().await } } => {
            return generation_cancelled(access.caller);
        }
        made = torch_client.generate_image(&image) => made,
    };
    match made {
        Ok(result) => {
            access.caller.record(|record| record.report_images(1));
            super::openai_gateway_images::success(&result)
        }
        Err(error) => {
            if matches!(error, TorchImageError::Transport) {
                access.caller.record(RequestRecord::result_unknown);
            }
            let response = super::openai_gateway_images::provider_error(&error);
            engine.explain_response(response).await
        }
    }
}

/// Merge the model's saved settings into a generation request for the
/// runtime serving it. A value the request states explicitly wins; a saved
/// blank leaves the runtime's or model's own default.
async fn apply_saved_settings(
    state: &AppState,
    served: &ServedModelStatus,
    endpoint: OpenAiGatewayEndpoint,
    body: &mut Value,
) -> pumas_library::Result<()> {
    use pumas_library::models::{GenerationDialect, GenerationRoute};
    let route = match endpoint {
        OpenAiGatewayEndpoint::ChatCompletions => GenerationRoute::Chat,
        OpenAiGatewayEndpoint::Completions => GenerationRoute::Completion,
        _ => return Ok(()),
    };
    if !matches!(
        served.provider,
        RuntimeProviderId::Basalt
            | RuntimeProviderId::LlamaCpp
            | RuntimeProviderId::Vllm
            | RuntimeProviderId::Sglang
            | RuntimeProviderId::Strata
    ) {
        return Ok(());
    }
    if !body.is_object() {
        return Err(pumas_library::PumasError::InvalidParams {
            message: "Generation options must be a JSON object".into(),
        });
    }
    let saved = match state
        .api
        .get_applied_inference_settings(&served.model_id)
        .await
    {
        Ok(saved) => saved,
        // Basalt has always refused a request whose saved settings cannot
        // be read. llama.cpp, Strata, vLLM and SGLang served
        // requests before they took saved settings; an unreadable record
        // leaves them unchanged.
        Err(error) if served.provider != RuntimeProviderId::Basalt => {
            tracing::warn!("Sending no saved settings for {}: {error}", served.model_id);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let dialect = match served.provider {
        RuntimeProviderId::Basalt => GenerationDialect::Basalt,
        RuntimeProviderId::LlamaCpp => GenerationDialect::LlamaCpp,
        RuntimeProviderId::Vllm => GenerationDialect::Vllm,
        RuntimeProviderId::Sglang => GenerationDialect::Sglang,
        RuntimeProviderId::Strata => GenerationDialect::Strata,
        // Checked above: no other runtime takes saved generation settings.
        _ => return Ok(()),
    };
    if let Some(options) = body.as_object_mut() {
        pumas_library::models::apply_saved_generation_settings(dialect, route, &saved, options);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenAiGatewayEndpointPolicy {
    endpoint: OpenAiGatewayEndpoint,
    max_request_body_bytes: usize,
    /// When `generation` is true this is always `None`: the route uses the
    /// shared duration-unbounded generation transport with no total, read,
    /// idle, or elapsed deadline. Non-generation routes carry `Some` budget.
    generation: bool,
    request_timeout: Option<Duration>,
}

/// Whether a `/v1` path runs a generation (a lifetime that holds the
/// gateway's generation admission). Model lists, embeddings and the other
/// bounded requests do not.
pub(crate) fn openai_gateway_generates(path: &str) -> bool {
    openai_gateway_policy_for_path(path).is_some_and(|policy| policy.generation)
}

fn openai_gateway_policy_for_path(path: &str) -> Option<OpenAiGatewayEndpointPolicy> {
    match path {
        "/v1/images/generations" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::ImagesGenerations,
            max_request_body_bytes: 32 * 1024,
            generation: true,
            request_timeout: None,
        }),
        "/v1/models" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::Models,
            max_request_body_bytes: 0,
            generation: false,
            request_timeout: Some(OPENAI_GATEWAY_REQUEST_TIMEOUT),
        }),
        "/v1/chat/completions" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::ChatCompletions,
            max_request_body_bytes: OPENAI_CHAT_COMPLETIONS_BODY_BYTES,
            generation: true,
            request_timeout: None,
        }),
        "/v1/completions" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::Completions,
            max_request_body_bytes: OPENAI_COMPLETIONS_BODY_BYTES,
            generation: true,
            request_timeout: None,
        }),
        "/v1/embeddings" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::Embeddings,
            max_request_body_bytes: OPENAI_EMBEDDINGS_BODY_BYTES,
            generation: false,
            request_timeout: Some(OPENAI_GATEWAY_REQUEST_TIMEOUT),
        }),
        // A served reranker scores documents against a query. Like embeddings
        // it is a bounded, finite request with no generation lifetime.
        "/v1/rerank" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::Rerank,
            max_request_body_bytes: OPENAI_EMBEDDINGS_BODY_BYTES,
            generation: false,
            request_timeout: Some(OPENAI_GATEWAY_REQUEST_TIMEOUT),
        }),
        // Reached only through typed `decision` operations; not a public route.
        "/v1/systemone" => Some(OpenAiGatewayEndpointPolicy {
            endpoint: OpenAiGatewayEndpoint::SystemOne,
            max_request_body_bytes: OPENAI_EMBEDDINGS_BODY_BYTES,
            generation: false,
            request_timeout: Some(OPENAI_GATEWAY_REQUEST_TIMEOUT),
        }),
        _ => None,
    }
}

pub(crate) fn provider_supports_openai_gateway_endpoint(
    provider: pumas_library::models::RuntimeProviderId,
    endpoint: OpenAiGatewayEndpoint,
    registry: &ProviderRegistry,
) -> bool {
    registry
        .get(provider)
        .is_some_and(|behavior| behavior.supports_openai_endpoint(endpoint))
}

#[cfg(test)]
fn openai_model_entry(model: ServedModelStatus) -> Value {
    openai_model_entry_with(model, None, None)
}

/// Longest `engine` name or version reported, in bytes; consumers (such as
/// ct-agent) drop longer values, so a longer one is omitted, not cut.
const ENGINE_FIELD_MAX_BYTES: usize = 64;

/// One `/v1/models` entry. Beyond OpenAI's fields it says what serves the
/// model and what it can do, each field omitted when unknown:
///
/// - `engine`: `{"name", "version"}`, the runtime as its provider behaviour
///   names it and the installed version the serving instance launched from,
///   each at most [`ENGINE_FIELD_MAX_BYTES`];
/// - `capabilities`: the work labels of the capabilities available now (see
///   [`work_label`]), on any runtime, and the OpenAI media and chat
///   endpoints the model can be called through now (see
///   [`openai_endpoint_name`]). A Torch model's entry keeps its earlier
///   label, the work its slot does, first;
/// - `operations`: every capability available now that has no OpenAI
///   endpoint name, by its model-operations name, such as `text_embedding`,
///   `rerank`, `video_generation` or `mesh_generation`;
/// - `context_length`: the context window, in tokens, the serving was
///   launched with (`context_tokens` in `/v1/served-models`);
/// - `tool_calls` and `reasoning`: whether the serving's server parses the
///   model's tool calls and thinking into their OpenAI fields, with the
///   parser and what chose it, or why it parses none. Present for runtimes
///   where Pumas chooses the parser (vLLM, SGLang).
fn openai_model_entry_with(
    model: ServedModelStatus,
    torch_work: Option<TorchWork>,
    facts: Option<&ModelListFacts>,
) -> Value {
    let mut capabilities = Vec::new();
    if model.provider == RuntimeProviderId::Torch && !facts.is_some_and(|facts| facts.narrowed) {
        capabilities.push(torch_work.unwrap_or(TorchWork::Image).label().to_owned());
    }
    let mut operations = Vec::new();
    let mut entry = json!({
        "id": model.model_alias.unwrap_or(model.model_id),
        "object": "model",
        "created": 0,
        "owned_by": "pumas"
    });
    if let Some(facts) = facts {
        let reportable = |value: &&String| value.len() <= ENGINE_FIELD_MAX_BYTES;
        if let Some(name) = facts.engine_name.as_ref().filter(reportable) {
            entry["engine"] = json!({ "name": name });
            if let Some(version) = facts.engine_version.as_ref().filter(reportable) {
                entry["engine"]["version"] = json!(version);
            }
        }
        for capability in &facts.available {
            let endpoint = facts.endpoint_name(*capability);
            add_work(*capability, endpoint, &mut capabilities, &mut operations);
        }
    }
    if !capabilities.is_empty() {
        entry["capabilities"] = json!(capabilities);
    }
    if !operations.is_empty() {
        entry["operations"] = json!(operations);
    }
    if let Some(context) = model.context_size {
        entry["context_length"] = json!(context);
    }
    if let Some(device) = facts.and_then(|facts| facts.device) {
        entry["device"] = json!(device);
    }
    if let Some(tool_calls) = &model.tool_calls {
        entry["tool_calls"] = json!(tool_calls);
    }
    if let Some(reasoning) = &model.reasoning {
        entry["reasoning"] = json!(reasoning);
    }
    entry
}

/// Add what `/v1/models` calls a capability to an entry's `capabilities` and
/// `operations`.
fn add_work(
    capability: Capability,
    endpoint: Option<&str>,
    capabilities: &mut Vec<String>,
    operations: &mut Vec<String>,
) {
    let mut add_label = |name: &str| {
        if !capabilities.iter().any(|label| label == name) {
            capabilities.push(name.to_owned());
        }
    };
    // The work label comes first, so a model doing the same work reports the
    // same label on every runtime.
    if let Some(label) = work_label(capability) {
        add_label(label);
    }
    match endpoint {
        Some(endpoint) => add_label(endpoint),
        None => {
            let name = super::model_operations::enum_name(&capability);
            if !name.is_empty() && !operations.contains(&name) {
                operations.push(name);
            }
        }
    }
}

/// The `capabilities` and `operations` of a model that has these.
pub(super) fn openai_work(available: &[Capability]) -> (Vec<String>, Vec<String>) {
    let (mut capabilities, mut operations) = (Vec::new(), Vec::new());
    for capability in available {
        let endpoint = openai_endpoint_name(*capability);
        add_work(*capability, endpoint, &mut capabilities, &mut operations);
    }
    (capabilities, operations)
}

/// The work label `/v1/models` lists in `capabilities` for a capability
/// available now, on any runtime. The vocabulary is closed: the labels Torch
/// slots reported since v0.8.2 (`image_generation`, `video_generation`,
/// `audio_transcription`, `speech_generation`, `text_embedding`, `rerank`)
/// plus `mesh_generation` (trellis.cpp), each the capability's
/// model-operations name.
/// Every other capability has no work label.
fn work_label(capability: Capability) -> Option<&'static str> {
    Some(match capability {
        Capability::ImageGeneration => "image_generation",
        Capability::VideoGeneration => "video_generation",
        Capability::AudioTranscription => "audio_transcription",
        Capability::SpeechGeneration => "speech_generation",
        Capability::TextEmbedding => "text_embedding",
        Capability::Rerank => "rerank",
        Capability::MeshGeneration => "mesh_generation",
        Capability::ChatGeneration
        | Capability::TextGeneration
        | Capability::ImageToText
        | Capability::MultimodalEmbedding
        | Capability::Decision
        | Capability::AudioClassification => return None,
    })
}

/// The OpenAI endpoint a capability is called through on this gateway, by
/// the short name OpenAI-compatible clients use for it (`chat` for
/// `/v1/chat/completions`, `images` for `/v1/images/generations`,
/// `transcriptions` and `speech` for `/v1/audio/*`), or `None` for every
/// other capability, which `operations` lists. Whether a model has the
/// capability now comes from its descriptors, which require the provider
/// registry to support the endpoint. `videos` is not named: this gateway has
/// no OpenAI video route, so video generation is an operation.
pub(crate) fn openai_endpoint_name(capability: Capability) -> Option<&'static str> {
    Some(match capability {
        Capability::ChatGeneration | Capability::ImageToText => "chat",
        Capability::ImageGeneration => "images",
        Capability::AudioTranscription => "transcriptions",
        Capability::SpeechGeneration => "speech",
        Capability::TextGeneration
        | Capability::TextEmbedding
        | Capability::MultimodalEmbedding
        | Capability::Rerank
        | Capability::VideoGeneration
        | Capability::MeshGeneration
        | Capability::Decision
        | Capability::AudioClassification => return None,
    })
}

pub(super) fn provider_request_model_id(
    model: &ServedModelStatus,
    registry: &ProviderRegistry,
) -> String {
    registry
        .get(model.provider)
        .map(|behavior| {
            behavior
                .provider_request_model_id(model.model_id.as_str(), model.model_alias.as_deref())
        })
        .unwrap_or_else(|| model.model_id.clone())
}

fn openai_model_id(model: &ServedModelStatus) -> &str {
    model
        .model_alias
        .as_deref()
        .unwrap_or(model.model_id.as_str())
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum OpenAiServedModelLookup {
    Found(Box<ServedModelStatus>),
    NotFound,
    /// Served, but its llama.cpp router cannot route it now.
    Unavailable(UnroutableTarget),
    /// The caller may not use it for this operation.
    Denied(Denial),
    /// It is not loaded, and the scheduler did not have it loaded for the
    /// request. Only [`select_served_model`] answers this.
    Refused(ScheduleRefusal),
    /// A cloud provider's model the caller may use.
    Remote(Box<DiscoveredRemoteModel>),
    Ambiguous {
        code: ModelServeErrorCode,
        message: String,
    },
}

/// Why a served model cannot be routed now, as `/v1/models` reports it, and
/// whether retrying can help (an uncertain catalog needs a restart instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UnroutableTarget {
    pub(super) reason: &'static str,
    pub(super) retryable: bool,
}

/// A request for a model that cannot be routed now: 503 with the same reason
/// `/v1/models` gives, and `Retry-After` only when retrying can help.
fn unroutable_target_response(target: UnroutableTarget) -> Response {
    if target.retryable {
        return router_observation_unavailable(target.reason);
    }
    openai_error_response_with_code(
        StatusCode::SERVICE_UNAVAILABLE,
        ModelServeErrorCode::EndpointUnavailable,
        target.reason,
    )
}

/// The answer of a cloud provider's model.
async fn remote_answer(
    state: &Arc<AppState>,
    access: AccessTo<'_>,
    endpoint: OpenAiGatewayEndpoint,
    model: &DiscoveredRemoteModel,
    disconnect: Option<Extension<RequestDisconnect>>,
    body: Value,
) -> Response {
    let request = remote_requests::RemoteRequest {
        caller: access.caller,
        operation: access.operation,
        endpoint,
        body,
        disconnect: disconnect.map(|Extension(signal)| signal),
        only_text: false,
    };
    match remote_requests::answer(state, model, request).await {
        Ok(answer) => answer.into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The local model the request began with is not served any more, and a cloud
/// one has its name. A request never moves from one to the other.
fn now_a_cloud_model() -> Response {
    openai_error_response_with_code(
        StatusCode::SERVICE_UNAVAILABLE,
        ModelServeErrorCode::EndpointUnavailable,
        "The served model changed after this request was admitted; retry the request",
    )
}

/// Whether the served model's provider generates images through the gateway.
fn generates_images(served: &ServedModelStatus, registry: &ProviderRegistry) -> bool {
    provider_supports_openai_gateway_endpoint(
        served.provider,
        OpenAiGatewayEndpoint::ImagesGenerations,
        registry,
    ) && served.provider == RuntimeProviderId::Torch
}

/// The served model an image request names, when it does not generate images.
/// A model its router cannot route now counts too, when none of its servings
/// generates images: retrying could never make it, so it is refused for what
/// it is rather than asked to retry.
async fn served_model_that_makes_no_images(
    state: &AppState,
    access: AccessTo<'_>,
    requested: &str,
    profile: Option<&str>,
) -> Option<ServedModelStatus> {
    let registry = &state.provider_registry;
    match find_selected_served_model(state, access, requested, profile).await {
        Ok(OpenAiServedModelLookup::Found(served)) => {
            (!generates_images(&served, registry)).then_some(*served)
        }
        Ok(OpenAiServedModelLookup::Unavailable(_)) => {
            let snapshot = state.api.get_serving_status().await.ok()?.snapshot;
            let mut named = snapshot.served_models.into_iter().filter(|model| {
                (model.model_id == requested || model.model_alias.as_deref() == Some(requested))
                    && profile.is_none_or(|profile| model.profile_id.as_str() == profile)
            });
            let first = named.next()?;
            let none_makes_images = !generates_images(&first, registry)
                && named.all(|model| !generates_images(&model, registry));
            none_makes_images.then_some(first)
        }
        _ => None,
    }
}

/// An image request naming a model that does not generate images: 400
/// `unsupported_model`, saying what the model serves instead (its endpoint
/// names and other operations, as `/v1/models` lists them), when known.
async fn images_unsupported_by(
    state: &AppState,
    access: AccessTo<'_>,
    requested: &str,
    served: &ServedModelStatus,
) -> Response {
    let mut facts = model_list_facts(state, std::slice::from_ref(served)).await;
    if let Ok(policy) = state.api.access_policy() {
        for facts in facts.values_mut() {
            facts.narrow(|names| {
                access
                    .caller
                    .decide(&policy, &served.model_id, names)
                    .is_allowed()
            });
        }
    }
    let serves = facts
        .values()
        .next()
        .map(served_work_names)
        .unwrap_or_default();
    let message = if serves.is_empty() {
        format!("model \"{requested}\" does not generate images")
    } else {
        format!(
            "model \"{requested}\" does not generate images; it serves {}",
            serves.join(", ")
        )
    };
    super::openai_gateway_images::error(StatusCode::BAD_REQUEST, "unsupported_model", &message)
}

/// The work a model serves, by the names `/v1/models` uses: its OpenAI
/// endpoint names first, then its other operations.
fn served_work_names(facts: &ModelListFacts) -> Vec<String> {
    let mut endpoints = Vec::new();
    let mut operations = Vec::new();
    for capability in &facts.available {
        let (names, name) = match facts.endpoint_name(*capability) {
            Some(endpoint) => (&mut endpoints, endpoint.to_owned()),
            None => (
                &mut operations,
                super::model_operations::enum_name(capability),
            ),
        };
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    endpoints.extend(operations);
    endpoints
}

/// Who asks for a model, and the names of what for (empty: for anything).
#[derive(Clone, Copy)]
pub(super) struct AccessTo<'a> {
    pub(super) caller: &'a Caller,
    pub(super) operation: &'a [OperationName],
}

/// The names the gateway route at `path` can be granted by.
pub(super) fn operation_names(path: &str) -> Option<Vec<OperationName>> {
    openai_gateway_policy_for_path(path).map(|policy| endpoint_operation_names(policy.endpoint))
}

/// The names a gateway endpoint can be granted by.
fn endpoint_operation_names(endpoint: OpenAiGatewayEndpoint) -> Vec<OperationName> {
    let capability = match endpoint {
        OpenAiGatewayEndpoint::ChatCompletions => Capability::ChatGeneration,
        OpenAiGatewayEndpoint::Completions => Capability::TextGeneration,
        OpenAiGatewayEndpoint::Embeddings => Capability::TextEmbedding,
        OpenAiGatewayEndpoint::ImagesGenerations => Capability::ImageGeneration,
        OpenAiGatewayEndpoint::Rerank => Capability::Rerank,
        OpenAiGatewayEndpoint::SystemOne => Capability::Decision,
        OpenAiGatewayEndpoint::Models => return Vec::new(),
    };
    access::capability_names(capability)
}

/// [`find_selected_served_model`] for a request that will run on the model. If
/// the model is not loaded and the owner turned request scheduling on, the
/// request waits here while it is loaded (ADR 0021). `endpoint` is the OpenAI
/// one it came to.
pub(super) async fn select_served_model(
    state: &AppState,
    access: AccessTo<'_>,
    requested_model: &str,
    profile: Option<&str>,
    endpoint: Option<OpenAiGatewayEndpoint>,
) -> pumas_library::Result<OpenAiServedModelLookup> {
    let found = find_for_request(state, access, requested_model, profile).await?;
    if !matches!(
        found,
        OpenAiServedModelLookup::NotFound | OpenAiServedModelLookup::Denied(_)
    ) {
        return Ok(found);
    }
    let asked = Asked {
        caller: access.caller,
        operation: access.operation,
        model: requested_model,
        profile,
        endpoint,
    };
    // Boxed: a request for a served model does not carry its state.
    match Box::pin(state.request_scheduler.wait(state, asked)).await? {
        Waited::NotScheduled => Ok(found),
        Waited::Admitted => find_for_request(state, access, requested_model, profile).await,
        Waited::Refused(refusal) => Ok(OpenAiServedModelLookup::Refused(refusal)),
    }
}

/// [`find_selected_served_model`], for a request that may have waited. The model
/// it waited for can go by another name than the request used: someone else may
/// have started it.
pub(super) async fn find_for_request(
    state: &AppState,
    access: AccessTo<'_>,
    requested_model: &str,
    profile: Option<&str>,
) -> pumas_library::Result<OpenAiServedModelLookup> {
    let record = access.caller.open_record();
    match record.and_then(|record| record.slot().admitted_to()) {
        Some(ServingKey { model, profile }) => {
            find_selected_served_model(state, access, &model, Some(&profile)).await
        }
        None => find_selected_served_model(state, access, requested_model, profile).await,
    }
}

/// The endpoint a request at `path` is for, when it is one of OpenAI's.
pub(super) fn endpoint_of(path: &str) -> Option<OpenAiGatewayEndpoint> {
    openai_gateway_policy_for_path(path).map(|policy| policy.endpoint)
}

/// The model for a request. One with an `admission` had its model before, and
/// does not wait for it again.
async fn served_model_for(
    state: &AppState,
    access: AccessTo<'_>,
    model: &str,
    profile: Option<&str>,
    endpoint: Option<OpenAiGatewayEndpoint>,
    admission: Option<&OperationAdmission<'_>>,
) -> pumas_library::Result<OpenAiServedModelLookup> {
    match admission {
        Some(_) => find_for_request(state, access, model, profile).await,
        None => select_served_model(state, access, model, profile, endpoint).await,
    }
}

/// Wait for the model a request at `path` names, before the listener takes its
/// turn on it. What came of it is kept with the request, for the handler.
pub(crate) async fn wait_for_model(
    state: &AppState,
    caller: &Caller,
    path: &str,
    model: &str,
    profile: Option<&str>,
    capability: Option<Capability>,
) {
    let endpoint = endpoint_of(path);
    let operation = match path {
        "/v1/audio/transcriptions" => access::capability_names(Capability::AudioTranscription),
        "/v1/audio/speech" => access::capability_names(Capability::SpeechGeneration),
        _ => match endpoint {
            Some(endpoint) => endpoint_operation_names(endpoint),
            None => capability.map(access::capability_names).unwrap_or_default(),
        },
    };
    let operation = &operation;
    let access = AccessTo { caller, operation };
    // The handler asks again, and answers.
    let _ = select_served_model(state, access, model, profile, endpoint).await;
}

/// The scheduler's refusal in the error shape of the route at `path`.
fn schedule_refusal(path: &str, refusal: ScheduleRefusal) -> Response {
    let status = super::model_operations::status_for(refusal.code);
    access::refusal(path, status, refusal.code, &refusal.reason)
}

/// The one place a request is matched to a served model, so the caller's
/// access is decided for exactly the model that would run it. Profile
/// selection narrows the same alias-first resolver used by legacy routes.
pub(super) async fn find_selected_served_model(
    state: &AppState,
    access: AccessTo<'_>,
    requested_model: &str,
    profile: Option<&str>,
) -> pumas_library::Result<OpenAiServedModelLookup> {
    let mut snapshot = state.api.get_serving_status().await?.snapshot;
    if let Some(profile) = profile {
        snapshot
            .served_models
            .retain(|model| model.profile_id.as_str() == profile);
        snapshot
            .router_profiles
            .retain(|item| item.profile_id.as_str() == profile);
    }
    // A model that is being unloaded still is there for the requests it has.
    access.caller.record(|record| {
        for model in &mut snapshot.served_models {
            if model.load_state == ServedModelLoadState::Unloading
                && state.request_scheduler.has_let_on(record.slot(), model)
            {
                model.load_state = ServedModelLoadState::Loaded;
            }
        }
    });
    let policy = state.api.access_policy()?;
    let denied = |model_id: &str| {
        access
            .caller
            .decide(&policy, model_id, access.operation)
            .denied()
    };
    let named: Vec<String> = snapshot
        .served_models
        .iter()
        .filter(|model| {
            model.model_id == requested_model
                || model.model_alias.as_deref() == Some(requested_model)
        })
        .map(|model| model.model_id.clone())
        .collect();
    if named.is_empty() {
        let remote = super::remote_models::find(state, &policy, access, requested_model, profile);
        if let Some(found) = remote {
            return Ok(found);
        }
    }
    // Which model was meant, for the request's record: also when it is
    // refused.
    let meant = snapshot
        .served_models
        .iter()
        .find(|model| named.first() == Some(&model.model_id))
        .cloned();
    let found = resolve_openai_served_model(snapshot, requested_model);
    access.caller.record(|record| {
        let model = match &found {
            OpenAiServedModelLookup::Found(model) => Some(&**model),
            _ => meant.as_ref(),
        };
        match model {
            Some(model) => record.set_model(model, access.operation),
            None => record.set_operation(access.operation),
        }
    });
    let denial = match &found {
        OpenAiServedModelLookup::Found(model) => denied(&model.model_id),
        // Not served, or not routable to one: say so only to a caller that
        // may use a model of that name. The owner may use every local one.
        _ if named.is_empty() && access.caller.is_owner() => None,
        _ if named.is_empty() => access.caller.unknown_model(&policy),
        _ => {
            let denials: Vec<_> = named.iter().map_while(|id| denied(id)).collect();
            (denials.len() == named.len())
                .then(|| denials.into_iter().next())
                .flatten()
        }
    };
    Ok(match denial {
        Some(denial) => OpenAiServedModelLookup::Denied(access.caller.told(denial)),
        None => {
            let mut goes = false;
            if let OpenAiServedModelLookup::Found(model) = &found {
                access.caller.record(|record| {
                    let scheduler = &state.request_scheduler;
                    if scheduler.has_let_on(record.slot(), model) {
                        return;
                    }
                    goes = !scheduler.runs_on(record.slot(), access.caller, model);
                    // An unload that began since the list was read may have
                    // looked for requests before this one was counted.
                    if !goes && (state.api).is_serving_unload(&model.model_id, &model.profile_id) {
                        record.slot().leave();
                        goes = true;
                    }
                    if !goes {
                        record.started();
                    }
                });
            }
            match &found {
                OpenAiServedModelLookup::Found(model) if goes => {
                    let scheduler = &state.request_scheduler;
                    if scheduler.may_have_stayed(access.caller, model).await {
                        let again =
                            find_selected_served_model(state, access, requested_model, profile);
                        return Box::pin(again).await;
                    }
                    // It is being unloaded, which is as good as not loaded.
                    OpenAiServedModelLookup::NotFound
                }
                _ => found,
            }
        }
    })
}

fn resolve_openai_served_model(
    snapshot: ServingStatusSnapshot,
    requested_model: &str,
) -> OpenAiServedModelLookup {
    // Of the requested model's servings that cannot be routed now, report one
    // retrying can help with when there is one.
    let unavailable_target = snapshot
        .served_models
        .iter()
        .filter(|model| {
            model.model_id == requested_model
                || model.model_alias.as_deref() == Some(requested_model)
        })
        .filter_map(|model| {
            let reason = router_unroutable_reason(&snapshot.router_profiles, &model.profile_id)?;
            let retryable = snapshot
                .router_profiles
                .iter()
                .find(|profile| profile.profile_id == model.profile_id)
                .is_none_or(|profile| {
                    profile.catalog_state != pumas_library::models::RouterCatalogState::Uncertain
                });
            Some(UnroutableTarget { reason, retryable })
        })
        .max_by_key(|target| target.retryable);
    let loaded: Vec<ServedModelStatus> = snapshot
        .served_models
        .into_iter()
        .filter(|model| {
            model.load_state == ServedModelLoadState::Loaded
                && router_profile_current(&snapshot.router_profiles, &model.profile_id)
        })
        .collect();
    let alias_matches: Vec<ServedModelStatus> = loaded
        .iter()
        .filter(|model| model.model_alias.as_deref() == Some(requested_model))
        .cloned()
        .collect();

    if alias_matches.len() == 1 {
        return OpenAiServedModelLookup::Found(Box::new(alias_matches.into_iter().next().unwrap()));
    }
    if alias_matches.len() > 1 {
        return OpenAiServedModelLookup::Ambiguous {
            code: ModelServeErrorCode::DuplicateModelAlias,
            message: format!(
                "gateway model alias '{requested_model}' matches multiple served instances"
            ),
        };
    }

    let model_id_matches: Vec<ServedModelStatus> = loaded
        .into_iter()
        .filter(|model| model.model_id == requested_model)
        .collect();
    if model_id_matches.len() == 1 {
        return OpenAiServedModelLookup::Found(Box::new(
            model_id_matches.into_iter().next().unwrap(),
        ));
    }
    if model_id_matches.len() > 1 {
        return OpenAiServedModelLookup::Ambiguous {
            code: ModelServeErrorCode::AmbiguousModelRouting,
            message: format!(
                "base model id '{requested_model}' matches multiple served instances; request one of the listed gateway aliases instead"
            ),
        };
    }

    match unavailable_target {
        Some(target) => OpenAiServedModelLookup::Unavailable(target),
        None => OpenAiServedModelLookup::NotFound,
    }
}

/// Buffer one provider generation response into the public shape.
///
/// Dropping this future drops the provider request, which requests
/// cancellation through the closed transport without proving that provider
/// work stopped. A lost transport before a terminal result is an unknown
/// outcome: this proxy never claims provider cleanup and never replays.
/// Streaming bytes are progress information, not lease renewal; a connected
/// generation may legitimately remain silent until completion.
/// Buffer a provider answer into the public response. With `echo_model`, a
/// successful JSON object answer's `model` becomes the ID the client requested.
async fn proxy_response(
    response: reqwest::Response,
    echo_model: Option<&str>,
    caller: &Caller,
) -> Response {
    let status = response.status();
    if !status.is_success() {
        let reason = provider_error_reason(response, caller).await;
        return openai_public_error_response_with_reason(
            status,
            PublicError::unavailable_because(format!(
                "The provider refused the request with HTTP status {status}."
            )),
            reason.as_deref(),
        );
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| HeaderValue::from_str(value).ok());
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => {
                caller.record(RequestRecord::result_unknown);
                return openai_public_error_response(
                    StatusCode::BAD_GATEWAY,
                    PublicError::unavailable_because(
                        "The provider response ended before it was complete.",
                    ),
                );
            }
        };
        if bytes.len().saturating_add(chunk.len()) > OPENAI_GATEWAY_RESPONSE_BYTES {
            return openai_public_error_response(
                StatusCode::BAD_GATEWAY,
                PublicError::unavailable_because(format!(
                    "The provider response exceeds the gateway's {} MiB response limit.",
                    OPENAI_GATEWAY_RESPONSE_BYTES / (1024 * 1024)
                )),
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    if let Some(echoed) =
        echo_model.and_then(|model| super::openai_gateway_model_echo::echo_in_json(&bytes, model))
    {
        bytes = echoed;
    }
    response_with_bytes(status, content_type, Bytes::from(bytes))
}

fn response_with_bytes(
    status: StatusCode,
    content_type: Option<HeaderValue>,
    bytes: Bytes,
) -> Response {
    let mut headers = HeaderMap::new();
    if let Some(content_type) = content_type {
        headers.insert(header::CONTENT_TYPE, content_type);
    }
    (status, headers, bytes).into_response()
}

pub(crate) fn openai_error_response(status: StatusCode, message: impl Into<String>) -> Response {
    openai_error_response_body(status, message, None)
}

pub(crate) fn openai_error_response_with_code(
    status: StatusCode,
    code: ModelServeErrorCode,
    message: impl Into<String>,
) -> Response {
    openai_error_response_body(status, message, Some(code))
}

/// A managed llama.cpp router's model observation is reconnecting: refuse with
/// the reason and the observer's reconnect cadence as `Retry-After`, so a
/// client retries instead of treating the loaded model as gone.
fn router_observation_unavailable(message: &'static str) -> Response {
    let mut response = openai_error_response_with_code(
        StatusCode::SERVICE_UNAVAILABLE,
        ModelServeErrorCode::EndpointUnavailable,
        message,
    );
    let seconds = pumas_library::runtime_profiles::ROUTER_OBSERVATION_RETRY_AFTER
        .as_secs()
        .max(1);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    response
}

/// Every generation slot is in use. One frees as soon as any running
/// generation completes, so the smallest whole-second `Retry-After` applies.
fn generation_capacity_occupied() -> Response {
    let mut response = openai_error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "Generation capacity is occupied; retry when a running generation completes",
    );
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(crate::gateway_admission::GATEWAY_RETRY_AFTER_SECONDS),
    );
    response
}

/// Upper bound for reading a provider's own error reason.
const PROVIDER_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The provider's `error.message` (OpenAI and llama.cpp shape) or a top-level
/// string `error`/`message`, bounded. Other provider fields are not forwarded.
async fn provider_error_reason(response: reqwest::Response, caller: &Caller) -> Option<String> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        if bytes.len().saturating_add(chunk.len()) > PROVIDER_ERROR_BODY_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let reason = value
        .pointer("/error/message")
        .or_else(|| value.get("error"))
        .or_else(|| value.get("message"))?
        .as_str()?
        .trim();
    if reason.is_empty() {
        return None;
    }
    Some(match caller.is_owner() {
        true => crate::public_text::public_reason(reason),
        false => crate::public_text::engine_reason_for_others(reason),
    })
}

fn openai_public_error_response(status: StatusCode, error: PublicError) -> Response {
    openai_public_error_response_with_reason(status, error, None)
}

fn openai_public_error_response_with_reason(
    status: StatusCode,
    error: PublicError,
    reason: Option<&str>,
) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": reason.unwrap_or(&error.message),
                "type": "pumas_error",
                "code": error.code,
                "class": error.class,
            }
        })),
    )
        .into_response()
}

fn openai_error_response_body(
    status: StatusCode,
    message: impl Into<String>,
    code: Option<ModelServeErrorCode>,
) -> Response {
    let mut error = Map::new();
    error.insert("message".to_string(), Value::String(message.into()));
    error.insert("type".to_string(), Value::String("pumas_error".to_string()));
    if let Some(code) = code {
        error.insert(
            "code".to_string(),
            serde_json::to_value(code).unwrap_or_else(|_| json!("unknown")),
        );
    }
    (
        status,
        Json(json!({
            "error": Value::Object(error)
        })),
    )
        .into_response()
}

#[cfg(test)]
#[path = "openai_gateway_tests.rs"]
mod tests;

fn router_profile_current(
    profiles: &[pumas_library::models::RouterProfileSyncStatus],
    id: &pumas_library::models::RuntimeProfileId,
) -> bool {
    profiles
        .iter()
        .find(|profile| &profile.profile_id == id)
        .is_none_or(|profile| profile.is_observation_current())
}
