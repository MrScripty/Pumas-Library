//! The models of cloud providers in the `/v1` discovery routes (ADR 0018
//! section 4). A model is listed only to a caller the access policy grants
//! it to, and that has a budget to pay for it. What it can be asked for is
//! what its provider's adapter can send (`crate::plugins::remote`).

use super::model_operations::{bound, protocol_modalities};
use super::openai_gateway::{openai_work, AccessTo, OpenAiServedModelLookup};
use crate::access::{capability_names, Caller};
use crate::contract::model_operations::{
    Availability, AvailabilityReason, CapabilitiesResponse, Capability, CapabilityDescriptor,
    InputFormat, Modality, ModalitySet, OptionBound, OptionName, OutputFormat, RemoteModelStatus,
    SemanticTask, ServedModelEntry, CONTRACT_VERSION, MAX_BYTES, MAX_EVENT_BYTES,
};
use crate::plugins::remote::adapter;
use crate::request_record::RequestRecord;
use crate::server::AppState;
use pumas_library::access::{
    AccessPolicy, Denial, DenialCode, ExecutionLocation, ModelRef, OperationName, Principal,
};
use pumas_library::models::ServedModelStatus;
use pumas_library::plugins::manifest::GatewayEndpointKey;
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
pub(crate) fn denied(
    state: &AppState,
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
    operation: &[OperationName],
) -> Option<Denial> {
    caller
        .decide_model(policy, &model_ref(model), true, operation)
        .denied()
        .or_else(|| cannot_pay(state, caller, model))
}

/// Why `caller` may not use the model, whatever it was granted:
/// only the owner spends without a budget, and a connector's callers need
/// more than one.
fn cannot_pay(state: &AppState, caller: &Caller, model: &DiscoveredRemoteModel) -> Option<Denial> {
    let principal = caller.principal();
    let reason = match principal {
        Principal::Owner => return None,
        Principal::Plugin(id) => super::cloud_sharing::standing(state, id, model)
            .err()
            .map(|refusal| refusal.reason),
        _ => match state.api.usage_ledger() {
            Ok(ledger) => {
                let user = crate::request_record::user_of(state, caller);
                ledger.budget_missing(principal, user.as_deref(), &model.provider_id)
            }
            Err(_) => Some("cloud requests cannot be recorded now, so none is sent".to_owned()),
        },
    };
    reason.map(|reason| Denial {
        code: DenialCode::ModelNotGranted,
        reason,
    })
}

/// The cloud models `caller` may use, by id.
pub(super) fn granted(
    state: &AppState,
    policy: &AccessPolicy,
    caller: &Caller,
) -> Vec<DiscoveredRemoteModel> {
    let mut models = state.remote_providers.models();
    models.retain(|model| denied(state, model, policy, caller, &[]).is_none());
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
        (Some(model), None) => match cannot_pay(state, access.caller, &model) {
            // It was granted, so it may know what else it needs.
            Some(denial) => OpenAiServedModelLookup::Denied(denial),
            None => {
                access.caller.record(RequestRecord::started);
                OpenAiServedModelLookup::Remote(Box::new(model))
            }
        },
        (None, None) => OpenAiServedModelLookup::NotFound,
    })
}

/// Why a model that was there cannot be used any more.
pub(crate) const GONE: &str = "its provider does not have it any more, or is turned off";

/// Why the model cannot be used now, as its code and what `caller` is told.
/// The owner's own reason can name the variable, address or keychain trouble
/// of their API key, so anyone else is told only the state.
pub(crate) fn unavailable(
    model: &DiscoveredRemoteModel,
    caller: &Caller,
) -> Option<(&'static str, String)> {
    let (code, reason) = model.unavailable()?;
    let name = &model.provider_name;
    let mut reason = match code {
        _ if caller.is_owner() => reason,
        "missing_credential" => format!("{name}: Pumas has no API key that the provider accepts"),
        "rate_limited" if model.waits_alone() => {
            format!("{name}: the provider asked Pumas to wait with this model")
        }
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

/// How a capability is asked of a cloud model: the endpoint, and the typed
/// formats Pumas can send and read. `None`: no family has an adapter for it.
fn form(
    capability: Capability,
) -> Option<(GatewayEndpointKey, Vec<InputFormat>, Vec<OutputFormat>)> {
    use InputFormat as Input;
    Some(match capability {
        Capability::ChatGeneration => (
            GatewayEndpointKey::Chat,
            vec![Input::MessagesText, Input::MessagesMultimodal],
            vec![OutputFormat::Text],
        ),
        Capability::ImageToText => (
            GatewayEndpointKey::Chat,
            vec![Input::PngBase64, Input::JpegBase64, Input::MessagesImage],
            vec![OutputFormat::Text],
        ),
        Capability::TextEmbedding => (
            GatewayEndpointKey::Embedding,
            vec![Input::Text, Input::TextBatch],
            vec![OutputFormat::EmbeddingsFloat32],
        ),
        Capability::ImageGeneration => (
            GatewayEndpointKey::ImageGeneration,
            vec![Input::Text],
            vec![OutputFormat::PngBase64],
        ),
        _ => return None,
    })
}

/// Whether the provider's list says what its models do.
fn states_work(model: &RemoteModel) -> bool {
    model.capabilities.is_some()
        || model.category.is_some()
        || model.input_modalities.is_some()
        || model.output_modalities.is_some()
}

/// Every capability of the model, whatever its provider's state is now. A
/// provider that does not say what its models do is taken to do what its
/// endpoints do; `remote.capabilities_stated` tells the two apart.
pub(super) fn capabilities_of(
    state: &AppState,
    model: &DiscoveredRemoteModel,
) -> Vec<CapabilityDescriptor> {
    let facts = &model.entry.model;
    let modalities = modalities(facts);
    let manifest = state.remote_providers.split_model_id(&facts.id);
    let serves = |capability| {
        let (manifest, _) = manifest?;
        let (endpoint, inputs, outputs) = form(capability)?;
        adapter(manifest)?
            .serves(manifest, endpoint)
            .then_some((inputs, outputs))
    };
    let stated = states_work(facts);
    let work = if stated {
        work(facts, &modalities)
    } else {
        [
            (Capability::ChatGeneration, SemanticTask::ChatGeneration),
            (Capability::TextEmbedding, SemanticTask::TextEmbedding),
            (Capability::ImageGeneration, SemanticTask::TextToImage),
        ]
        .into_iter()
        .filter(|(capability, _)| serves(*capability).is_some())
        .collect()
    };
    work.into_iter()
        .map(|(capability, semantic_task)| {
            let (accepts, produces) = protocol_modalities(capability);
            let takes = |kind: &Modality| match stated && !modalities.input.is_empty() {
                true => modalities.input.contains(kind),
                // Every family has a place for these two in a chat.
                false => matches!(kind, Modality::Text | Modality::Image),
            };
            let form = serves(capability);
            let availability = match form {
                Some(_) => Availability::Available,
                None => Availability::unavailable(AvailabilityReason::UnsupportedAdapter),
            };
            let streaming = capability == Capability::ChatGeneration && form.is_some();
            let (input_formats, output_formats) = form.unwrap_or_default();
            CapabilityDescriptor {
                capability,
                semantic_task,
                input_formats,
                output_formats,
                input_modalities: accepts
                    .iter()
                    // An image to edit has no place in the request yet.
                    .filter(|kind| match capability {
                        Capability::ImageGeneration => **kind == Modality::Text,
                        _ => takes(kind),
                    })
                    .copied()
                    .collect(),
                output_modalities: produces.to_vec(),
                streaming,
                availability,
                option_bounds: option_bounds(capability, facts),
                voices: Vec::new(),
                option_choices: Vec::new(),
                image_roles: Vec::new(),
            }
        })
        .collect()
}

/// The limits the provider states, and the least of what Pumas asks for.
fn option_bounds(capability: Capability, model: &RemoteModel) -> Vec<OptionBound> {
    let any = f64::from(u32::MAX);
    match capability {
        Capability::ChatGeneration | Capability::ImageToText => {
            let most = model.max_output_tokens.or(model.context_length);
            let most = most.map_or(any, |most| most as f64);
            vec![bound(OptionName::MaxTokens, 1., most)]
        }
        Capability::TextEmbedding => vec![bound(OptionName::Dimensions, 1., any)],
        Capability::ImageGeneration => vec![
            bound(OptionName::Width, 1., any),
            bound(OptionName::Height, 1., any),
        ],
        _ => Vec::new(),
    }
}

/// The capabilities the caller may use, as they are now.
fn descriptors(
    state: &AppState,
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> Vec<CapabilityDescriptor> {
    let mut capabilities = capabilities_of(state, model);
    capabilities.retain(|descriptor| {
        let names = capability_names(descriptor.capability);
        denied(state, model, policy, caller, &names).is_none()
    });
    if let Some((code, _)) = model.unavailable() {
        for descriptor in &mut capabilities {
            if descriptor.availability.available() {
                descriptor.availability = Availability::unavailable(why(code));
                descriptor.streaming = false;
            }
        }
    }
    capabilities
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
        capabilities_stated: states_work(facts),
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
    state: &AppState,
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> ServedModelEntry {
    let facts = &model.entry.model;
    ServedModelEntry {
        model: facts.id.clone(),
        profile: model.provider_id.clone(),
        model_id: facts.id.clone(),
        provider: model.provider_id.clone(),
        load_state: "remote".to_owned(),
        context_tokens: context_tokens(facts),
        profile_required: false,
        license: None,
        capabilities: descriptors(state, model, policy, caller),
        modalities: modalities(facts),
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
    state: &AppState,
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> CapabilitiesResponse {
    let entry = served_entry(state, model, policy, caller);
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
/// `capabilities` and `operations` name what the caller can use now, as for a
/// local model.
pub(super) fn openai_entry(
    state: &AppState,
    model: &DiscoveredRemoteModel,
    policy: &AccessPolicy,
    caller: &Caller,
) -> Result<Value, Value> {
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
    let usable: Vec<_> = descriptors(state, model, policy, caller)
        .into_iter()
        .filter(|descriptor| descriptor.availability.available())
        .map(|descriptor| descriptor.capability)
        .collect();
    let (endpoints, operations) = openai_work(&usable);
    if !endpoints.is_empty() {
        entry["capabilities"] = json!(endpoints);
    }
    if !operations.is_empty() {
        entry["operations"] = json!(operations);
    }
    Ok(entry)
}

#[cfg(test)]
#[path = "remote_models_tests.rs"]
pub(super) mod tests;
