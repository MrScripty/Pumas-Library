//! The models of cloud providers in the `/v1` discovery routes (ADR 0018
//! section 4). A model is listed only to a caller the access policy grants
//! it to. Pumas sends no request to a provider yet: a capability is
//! `unsupported_adapter`, and a request is refused with the reason.

use super::model_operations::{bound, protocol_modalities};
use super::openai_gateway::{AccessTo, OpenAiServedModelLookup};
use crate::access::{capability_names, Caller};
use crate::contract::model_operations::{
    Availability, AvailabilityReason, CapabilitiesResponse, Capability, CapabilityDescriptor,
    Modality, ModalitySet, OptionName, RemoteModelStatus, SemanticTask, ServedModelEntry,
    CONTRACT_VERSION, MAX_BYTES, MAX_EVENT_BYTES,
};
use crate::server::AppState;
use pumas_library::access::{AccessPolicy, Denial, ExecutionLocation, ModelRef, OperationName};
use pumas_library::models::ServedModelStatus;
use pumas_library::plugins::remote_provider::RemoteModality;
use pumas_library::remote_providers::catalog::RemoteModel;
use pumas_library::remote_providers::pricing::ModelPricing;
use pumas_library::remote_providers::{DiscoveredRemoteModel, ProviderState};
use serde_json::{json, Value};

/// Where a served library model runs: `remote` when its external profile
/// names a server on another machine.
pub(super) fn execution_location(served: &ServedModelStatus) -> ExecutionLocation {
    match &served.endpoint_url {
        Some(endpoint) if !endpoint.is_loopback() => ExecutionLocation::Remote,
        _ => ExecutionLocation::Local,
    }
}

fn model_ref(model: &DiscoveredRemoteModel) -> ModelRef {
    ModelRef::Remote {
        provider: model.provider_id.clone(),
        model: model.entry.model.provider_model_id.clone(),
    }
}

/// Why `caller` may not use the model for the operation, if so.
pub(super) fn denied(
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
    operation: &[OperationName],
) -> Option<Denial> {
    caller
        .decide_model(policy, &model_ref(model), true, operation)
        .denied()
}

fn is_granted(
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
    operation: &[OperationName],
) -> bool {
    denied(model, policy, caller, operation).is_none()
}

/// The cloud models `caller` may use, by id.
pub(super) fn granted(
    state: &AppState,
    policy: &AccessPolicy,
    caller: &Caller,
) -> Vec<DiscoveredRemoteModel> {
    let mut models = state.remote_providers.models();
    models.retain(|model| is_granted(model, policy, caller, &[]));
    models.sort_by(|left, right| left.entry.model.id.cmp(&right.entry.model.id));
    models
}

/// The cloud model called `id`, or why there is none for this caller. `None`
/// when `id` does not begin with a provider's id.
pub(super) fn find(
    state: &AppState,
    policy: &AccessPolicy,
    access: AccessTo<'_>,
    id: &str,
    profile: Option<&str>,
) -> Option<OpenAiServedModelLookup> {
    let (provider, model_id) = state.remote_providers.split_model_id(id)?;
    let asked = ModelRef::Remote {
        provider: provider.id.clone(),
        model: model_id.to_owned(),
    };
    // A provider's connection is the profile of its models.
    let found = state
        .remote_providers
        .model(id)
        .filter(|_| profile.is_none_or(|profile| profile == provider.id));
    access.caller.record(|record| match &found {
        Some(_) => record.set_cloud_model(&provider.id, asked.clone(), access.operation),
        None => record.set_operation(access.operation),
    });
    let decision = access
        .caller
        .decide_model(policy, &asked, found.is_some(), access.operation);
    Some(match (found, decision.denied()) {
        (None, _) if access.caller.is_owner() => OpenAiServedModelLookup::NotFound,
        (_, Some(denial)) => OpenAiServedModelLookup::Denied(access.caller.told(denial)),
        (Some(model), None) => OpenAiServedModelLookup::Remote(Box::new(model)),
        (None, None) => OpenAiServedModelLookup::NotFound,
    })
}

/// Why the model cannot be used now, as its code and what `caller` is told.
/// The owner's own reason can name the variable, address or keychain trouble
/// of their API key, so anyone else is told only the state.
fn unavailable(model: &DiscoveredRemoteModel, caller: &Caller) -> Option<(&'static str, String)> {
    let (code, reason) = model.unavailable()?;
    let name = &model.provider_name;
    let mut reason = match code {
        _ if caller.is_owner() => reason,
        "missing_credential" => format!("{name}: Pumas has no API key that the provider accepts"),
        "rate_limited" => format!("{name}: the provider asked Pumas to wait"),
        _ => reason,
    };
    if let (AvailabilityReason::RateLimited, Some(at)) = (why(code), &model.status.retry_at) {
        reason = format!("{reason}; try again after {at}");
    }
    Some((code, reason))
}

fn why(code: &str) -> AvailabilityReason {
    match code {
        "missing_credential" => AvailabilityReason::MissingCredential,
        "rate_limited" => AvailabilityReason::RateLimited,
        "retired" => AvailabilityReason::Retired,
        _ => AvailabilityReason::UnsupportedAdapter,
    }
}

/// Why a request for the model is not sent.
pub(super) fn refusal(model: &DiscoveredRemoteModel, caller: &Caller) -> String {
    match unavailable(model, caller) {
        Some((_, reason)) => reason,
        None => format!(
            "this version of Pumas lists the models of {} and does not send requests to them",
            model.provider_name
        ),
    }
}

fn modality(modality: RemoteModality) -> Option<Modality> {
    Some(match modality {
        RemoteModality::Text => Modality::Text,
        RemoteModality::Image => Modality::Image,
        RemoteModality::Audio => Modality::Audio,
        RemoteModality::Video => Modality::Video,
        RemoteModality::Json => Modality::Json,
        RemoteModality::Vector => Modality::Vector,
        _ => return None,
    })
}

fn modalities(model: &RemoteModel) -> ModalitySet {
    let known = |stated: &Option<Vec<RemoteModality>>| {
        let mut known: Vec<Modality> = Vec::new();
        for stated in stated.iter().flatten().copied().filter_map(modality) {
            if !known.contains(&stated) {
                known.push(stated);
            }
        }
        known
    };
    ModalitySet {
        input: known(&model.input_modalities),
        output: known(&model.output_modalities),
        unavailable: Vec::new(),
    }
}

/// What a model does, from what its provider states of it: the work it names,
/// or else what its modalities tell. A provider that states neither leaves
/// this empty; nothing is guessed from a name.
fn work(model: &RemoteModel, modalities: &ModalitySet) -> Vec<(Capability, SemanticTask)> {
    const CHAT: (Capability, SemanticTask) =
        (Capability::ChatGeneration, SemanticTask::ChatGeneration);
    const TRANSCRIBE: (Capability, SemanticTask) =
        (Capability::AudioTranscription, SemanticTask::SpeechToText);
    if let Some(stated) = &model.capabilities {
        return stated.iter().filter_map(stated_work).collect();
    }
    match model.category.as_deref() {
        Some("reranker") => return vec![(Capability::Rerank, SemanticTask::Rerank)],
        Some("decision") => return vec![(Capability::Decision, SemanticTask::Decision)],
        Some("audio") => return vec![TRANSCRIBE],
        _ => {}
    }
    let takes = |modality| modalities.input.contains(&modality);
    let gives = |modality| modalities.output.contains(&modality);
    let mut work = Vec::new();
    if gives(Modality::Text) {
        if takes(Modality::Text) {
            work.push(CHAT);
            if takes(Modality::Image) {
                work.push((Capability::ImageToText, SemanticTask::ImageToText));
            }
        } else if takes(Modality::Audio) {
            work.push(TRANSCRIBE);
        }
    }
    if gives(Modality::Vector) {
        if takes(Modality::Text) {
            work.push((Capability::TextEmbedding, SemanticTask::TextEmbedding));
        }
        if takes(Modality::Image) || takes(Modality::Audio) {
            work.push((
                Capability::MultimodalEmbedding,
                SemanticTask::MultimodalEmbedding,
            ));
        }
    }
    if gives(Modality::Image) {
        work.push((Capability::ImageGeneration, SemanticTask::TextToImage));
    }
    if gives(Modality::Video) {
        work.push((Capability::VideoGeneration, SemanticTask::TextToVideo));
    }
    if gives(Modality::Audio) && !gives(Modality::Text) {
        work.push((Capability::SpeechGeneration, SemanticTask::TextToSpeech));
    }
    work
}

/// The capability a manifest names, with its task.
fn stated_work(name: &OperationName) -> Option<(Capability, SemanticTask)> {
    let capability = Capability::ALL
        .into_iter()
        .find(|capability| super::model_operations::enum_name(capability) == name.as_str())?;
    let task = match capability {
        Capability::ChatGeneration => SemanticTask::ChatGeneration,
        Capability::ImageGeneration => SemanticTask::TextToImage,
        Capability::SpeechGeneration => SemanticTask::TextToSpeech,
        Capability::AudioTranscription => SemanticTask::SpeechToText,
        Capability::VideoGeneration => SemanticTask::TextToVideo,
        Capability::TextEmbedding => SemanticTask::TextEmbedding,
        Capability::Rerank => SemanticTask::Rerank,
        Capability::Decision => SemanticTask::Decision,
        // No provider states another; a manifest that does needs its task.
        _ => return None,
    };
    Some((capability, task))
}

fn availability(model: &DiscoveredRemoteModel) -> Availability {
    Availability::unavailable(why(model.unavailable().map_or("", |(code, _)| code)))
}

/// The capabilities the caller may use. No format is listed, since none can
/// be sent yet.
fn descriptors(
    model: &DiscoveredRemoteModel,
    modalities: &ModalitySet,
    policy: &AccessPolicy,
    caller: &Caller,
) -> Vec<CapabilityDescriptor> {
    let facts = &model.entry.model;
    work(facts, modalities)
        .into_iter()
        .filter(|(capability, _)| is_granted(model, policy, caller, &capability_names(*capability)))
        .map(|(capability, semantic_task)| {
            let (accepts, produces) = protocol_modalities(capability);
            let writes = produces.contains(&Modality::Text);
            CapabilityDescriptor {
                capability,
                semantic_task,
                input_formats: Vec::new(),
                output_formats: Vec::new(),
                input_modalities: accepts
                    .iter()
                    .filter(|accepted| modalities.input.contains(accepted))
                    .copied()
                    .collect(),
                output_modalities: produces.to_vec(),
                streaming: false,
                availability: availability(model),
                option_bounds: facts
                    .max_output_tokens
                    .filter(|_| writes)
                    .map(|most| bound(OptionName::MaxTokens, 1., most as f64))
                    .into_iter()
                    .collect(),
                voices: Vec::new(),
                option_choices: Vec::new(),
                image_roles: Vec::new(),
            }
        })
        .collect()
}

/// The provider's price for the caller. Why a price is old can name the
/// owner's key setup, as the reasons above.
fn pricing(model: &DiscoveredRemoteModel, caller: &Caller) -> Option<ModelPricing> {
    const OLD: &str = "the price could not be read again";
    let mut pricing = model.entry.model.pricing.clone()?;
    if !caller.is_owner() {
        let whole = pricing.stale_reason.iter_mut();
        let single = pricing
            .prices
            .iter_mut()
            .filter_map(|price| price.old.as_mut());
        for reason in whole.chain(single.map(|old| &mut old.reason)) {
            *reason = OLD.to_owned();
        }
    }
    Some(pricing)
}

fn status(model: &DiscoveredRemoteModel, caller: &Caller) -> RemoteModelStatus {
    let facts = &model.entry.model;
    let name = &model.provider_name;
    let reason = match model.status.state {
        _ if caller.is_owner() => model.status.reason.clone(),
        ProviderState::ProviderError => Some(format!("{name}: the last read failed")),
        ProviderState::MissingCredential | ProviderState::RateLimited => {
            unavailable(model, caller).map(|(_, reason)| reason)
        }
        _ => None,
    };
    RemoteModelStatus {
        provider_name: model.provider_name.clone(),
        provider_model_id: facts.provider_model_id.clone(),
        state: model.status.state,
        state_reason: reason,
        retry_at: model.status.retry_at.clone(),
        lifecycle: facts.lifecycle.clone(),
        model_family: facts.model_family.clone(),
        weights_repo: facts.weights_repo.clone(),
        observed_at: model.observed_at.clone(),
        source: model.source.clone(),
    }
}

fn context_tokens(model: &RemoteModel) -> Option<u32> {
    model
        .context_length
        .and_then(|length| length.try_into().ok())
}

/// The model's `/v1/served-models` entry.
pub(super) fn served_entry(
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> ServedModelEntry {
    let facts = &model.entry.model;
    let modalities = modalities(facts);
    ServedModelEntry {
        model: facts.id.clone(),
        profile: model.provider_id.clone(),
        model_id: facts.id.clone(),
        provider: model.provider_id.clone(),
        load_state: "remote".to_owned(),
        context_tokens: context_tokens(facts),
        profile_required: false,
        license: None,
        capabilities: descriptors(model, &modalities, policy, caller),
        modalities,
        tool_calls: None,
        reasoning: None,
        execution_location: ExecutionLocation::Remote,
        remote: Some(status(model, caller)),
        // The provider's price can be missing beside one the owner entered.
        pricing_reason: facts
            .pricing_reason
            .clone()
            .filter(|_| facts.pricing.is_none()),
        pricing: pricing(model, caller),
        data_controls: model.data_controls.clone(),
    }
}

/// The model's `/v1/capabilities` answer.
pub(super) fn capabilities(
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> CapabilitiesResponse {
    let entry = served_entry(model, policy, caller);
    CapabilitiesResponse {
        supported_contract_versions: vec![CONTRACT_VERSION],
        model: entry.model,
        profile: entry.profile,
        max_request_bytes: MAX_BYTES,
        max_response_bytes: MAX_BYTES,
        max_stream_event_bytes: MAX_EVENT_BYTES,
        context_tokens: entry.context_tokens,
        license: None,
        modalities: entry.modalities,
        capabilities: entry.capabilities,
        tool_calls: None,
        reasoning: None,
        execution_location: entry.execution_location,
        remote: entry.remote,
        pricing: entry.pricing,
        pricing_reason: entry.pricing_reason,
        data_controls: entry.data_controls,
    }
}

/// The model in `/v1/models`: `Ok` for `data`, `Err` for `unavailable`.
/// `capabilities` and `operations` name what can be used now, so they are
/// absent while no request can be sent.
pub(super) fn openai_entry(model: &DiscoveredRemoteModel, caller: &Caller) -> Result<Value, Value> {
    let facts = &model.entry.model;
    if let Some((code, reason)) = unavailable(model, caller) {
        return Err(json!({
            "id": facts.id,
            "profiles": [model.provider_id],
            "code": code,
            "reason": reason,
            "execution_location": ExecutionLocation::Remote,
            "provider": model.provider_id,
        }));
    }
    let mut entry = json!({
        "id": facts.id,
        "object": "model",
        "created": facts.created.unwrap_or(0),
        "owned_by": model.provider_id,
        "profiles": [model.provider_id],
        "execution_location": ExecutionLocation::Remote,
        "provider": model.provider_id,
    });
    if let Some(context) = facts.context_length {
        entry["context_length"] = json!(context);
    }
    Ok(entry)
}

#[cfg(test)]
#[path = "remote_models_tests.rs"]
mod tests;
