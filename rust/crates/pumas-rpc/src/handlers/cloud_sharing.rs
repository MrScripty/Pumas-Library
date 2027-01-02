//! Whether a cloud model can be shared through a connector (ADR 0018
//! section 6). Its callers are strangers who spend the owner's money, so the
//! limits come first: a model is offered only while its cost has a bound, the
//! owner accepted the notice of its provider, and a budget made for the
//! connector has room for the longest request. Everything that shares, lists,
//! admits or shows such a model asks here.

use super::remote_models;
use crate::connector_listener::{CloudOffer, CloudSharing};
use crate::contract::{
    CloudSharingCode, CloudSharingRefusal, ConnectorCloudModel, ConnectorCloudProvider,
};
use crate::plugins::remote::{adapter, longest_chat};
use crate::server::AppState;
use chrono::Utc;
use futures::future::BoxFuture;
use pumas_library::access::{AccessQuery, ModelRef, Principal};
use pumas_library::plugins::connector::ConnectorManifest;
use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{PriceUnit, PricingSource, RemoteModality};
use pumas_library::remote_providers::catalog::RemoteModel;
use pumas_library::remote_providers::cost::{upper_bound, Quote};
use pumas_library::remote_providers::pricing::{Price, PriceOrigin};
use pumas_library::remote_providers::{
    same_site, DiscoveredRemoteModel, SharedWith, SharingProvider,
};
use pumas_library::usage::{Allowance, Shortfall, UpperBound};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use tokio::sync::watch;

fn refusal(code: CloudSharingCode, reason: impl Into<String>) -> CloudSharingRefusal {
    CloudSharingRefusal {
        code,
        reason: reason.into(),
    }
}

/// The connector as the provider's notice names it.
pub(crate) fn shared_with(connector: &ConnectorManifest) -> SharedWith {
    SharedWith {
        id: connector.id.clone(),
        network: connector.connector.network.display_name.clone(),
    }
}

pub(super) fn connector<'a>(
    state: &'a AppState,
    id: &str,
) -> Result<&'a ConnectorManifest, CloudSharingRefusal> {
    state.plugin_registry.connector(id).ok_or_else(|| {
        refusal(
            CloudSharingCode::UnknownModel,
            format!("no connector plugin is named {id:?}"),
        )
    })
}

/// Whether `host` belongs to a network that `connectors` share models with.
pub(crate) fn network_of<'a>(
    connectors: impl IntoIterator<Item = &'a ConnectorManifest>,
    host: &str,
) -> Option<&'a str> {
    connectors.into_iter().find_map(|connector| {
        let network = &connector.connector.network;
        let server = url::Url::parse(&network.default_server).ok()?;
        same_site(host, server.host_str()?).then_some(&*network.display_name)
    })
}

/// Why no model of the provider is ever shared: a request could come back to
/// this machine, or to the network it came from. Only addresses are compared.
/// What stands behind an address that is not one of these cannot be told.
fn leads_back(state: &AppState, provider: &SharingProvider) -> Option<CloudSharingRefusal> {
    let refuse = |reason| Some(refusal(CloudSharingCode::LeadsBack, reason));
    let name = &provider.name;
    if let Some(network) = &provider.shared_network {
        let network = (state.plugin_registry.connectors())
            .map(|connector| &connector.connector.network)
            .find(|known| known.id == *network)
            .map_or(&**network, |known| &*known.display_name);
        return refuse(format!(
            "its models run on computers that others share with {network}. Sharing one again \
             could send a request round in a loop"
        ));
    }
    if provider.is_elsewhere {
        return refuse(format!(
            "you entered another address for {name}. Pumas cannot tell where that leads, and it \
             could be back to this computer"
        ));
    }
    let host = provider.host.as_deref().unwrap_or_default();
    let network = network_of(state.plugin_registry.connectors(), host)?;
    refuse(format!(
        "{name} is reached through {network}, so a request could go round in a loop"
    ))
}

/// The most one request can use, or why the model cannot be shared whatever
/// the owner sets.
fn longest(
    state: &AppState,
    model: &DiscoveredRemoteModel,
) -> Result<UpperBound, CloudSharingRefusal> {
    use crate::contract::model_operations::Capability;
    let facts = &model.entry.model;
    let is_chat = remote_models::capabilities_of(state, model)
        .iter()
        .any(|it| it.capability == Capability::ChatGeneration && it.availability.available());
    // Where the provider does not state what the model makes, its prices tell.
    let shape = longest_chat().shape(facts, u64::MAX);
    let stated = facts.output_modalities.iter().flatten();
    let only_text = (stated.chain(&shape.output))
        .all(|kind| matches!(kind, RemoteModality::Text | RemoteModality::Json));
    if !is_chat || !only_text {
        return Err(refusal(
            CloudSharingCode::NotTextChat,
            "only chat models that answer with text alone can be shared from a cloud provider",
        ));
    }
    let unbounded = |reason: String| {
        let reason = format!("the most a request can cost is not known: {reason}");
        refusal(CloudSharingCode::CostUnknown, reason)
    };
    if facts.context_length.is_none() {
        return Err(unbounded(format!(
            "{} does not state how long a request to this model can be",
            model.provider_name
        )));
    }
    let manifest = (state.remote_providers.split_model_id(&facts.id)).map(|(manifest, _)| manifest);
    let currency = manifest.map_or("", |manifest| &*manifest.remote.currency);
    // What the provider itself says, whether or not the owner's price is used.
    let stated = match &facts.pricing {
        Some(pricing) if pricing.source == PriceOrigin::Owner => {
            model.entry.provider_pricing.as_ref()
        }
        pricing => pricing.as_ref(),
    };
    let in_list = manifest
        .is_some_and(|manifest| matches!(manifest.remote.pricing, PricingSource::Catalog(_)));
    if in_list && stated.is_none() {
        // Such as one that passes a request on to a model of its choice.
        return Err(unbounded(format!(
            "{} lists no fixed price for this model, and yours does not limit what it does with a \
             request",
            model.provider_name
        )));
    }
    let old = (facts.pricing.as_ref()).and_then(|pricing| pricing.stale_reason.as_deref());
    if let Some(reason) = old {
        return Err(unbounded(format!(
            "its price of today could not be read: {reason}"
        )));
    }
    let searches = stated.is_some_and(|pricing| {
        let is_free = |price: &Price| {
            price
                .amount
                .bytes()
                .all(|digit| matches!(digit, b'0' | b'.'))
        };
        (pricing.prices.iter())
            .filter(|price| !is_free(price))
            .map(|price| Some(price.unit))
            .chain(pricing.unread_prices.iter().map(|price| price.unit))
            .any(|unit| unit == Some(PriceUnit::WebSearch))
    });
    if searches {
        return Err(unbounded(format!(
            "{} charges for each web search this model makes, and nothing says how many it makes \
             by itself",
            model.provider_name
        )));
    }
    let quote = Quote::new(facts.pricing.as_ref(), &shape, Utc::now());
    let bound = upper_bound(
        quote.as_ref(),
        &shape,
        currency,
        facts.pricing_reason.as_deref(),
    );
    match &bound.cost {
        Ok(_) => Ok(bound),
        Err(reason) => Err(unbounded(reason.clone())),
    }
}

/// What the owner still has to do before any model of the provider is shared.
fn owner_has_to(
    state: &AppState,
    connector_id: &str,
    provider: &SharingProvider,
) -> Option<CloudSharingRefusal> {
    if !provider.notice.accepted {
        return Some(refusal(
            CloudSharingCode::NoticeNotAccepted,
            format!(
                "you have not accepted what sharing the models of {} means",
                provider.name
            ),
        ));
    }
    budget_missing(state, connector_id, provider)
}

fn budget_missing(
    state: &AppState,
    connector_id: &str,
    provider: &SharingProvider,
) -> Option<CloudSharingRefusal> {
    let missing = |reason: String| refusal(CloudSharingCode::NoBudget, reason);
    let principal = Principal::Plugin(connector_id.to_owned());
    let ledger = match state.api.usage_ledger() {
        Ok(ledger) => ledger,
        Err(error) => return Some(missing(error.to_string())),
    };
    if let Some(reason) = ledger.unavailable() {
        return Some(missing(reason.to_owned()));
    }
    ledger.own_budget_missing(&principal, &provider.id)?;
    let network = connector(state, connector_id)
        .map_or(connector_id, |it| &*it.connector.network.display_name);
    Some(missing(format!(
        "set a budget in US dollars for {network} first, for {} or for all cloud models",
        provider.name
    )))
}

fn provider_of(
    state: &AppState,
    connector_id: &str,
    model: &DiscoveredRemoteModel,
) -> Result<SharingProvider, CloudSharingRefusal> {
    let with = shared_with(connector(state, connector_id)?);
    (state.remote_providers.sharing(&model.provider_id, &with))
        .filter(|provider| provider.is_on)
        .ok_or_else(|| {
            refusal(
                CloudSharingCode::UnknownModel,
                format!("{} is turned off", model.provider_name),
            )
        })
}

/// The most one request can use, when the connector may share the model at
/// all. How much of its budgets is spent is not looked at.
pub(super) fn standing(
    state: &AppState,
    connector_id: &str,
    model: &DiscoveredRemoteModel,
) -> Result<UpperBound, CloudSharingRefusal> {
    let provider = provider_of(state, connector_id, model)?;
    if let Some(refusal) = leads_back(state, &provider) {
        return Err(refusal);
    }
    let longest = longest(state, model)?;
    match owner_has_to(state, connector_id, &provider) {
        Some(refusal) => Err(refusal),
        None => Ok(longest),
    }
}

async fn allowance(
    state: &AppState,
    connector_id: &str,
    provider: &str,
) -> Result<Allowance, CloudSharingRefusal> {
    let failed = |reason: String| refusal(CloudSharingCode::NoBudget, reason);
    let ledger = (state.api.usage_ledger()).map_err(|error| failed(error.to_string()))?;
    let principal = Principal::Plugin(connector_id.to_owned());
    (ledger.allowance(&principal, provider).await).map_err(|error| failed(error.to_string()))
}

fn room(allowance: &Allowance, longest: &UpperBound) -> Result<(), CloudSharingRefusal> {
    allowance.room_for(longest).map_err(|short| {
        let code = match &short {
            Shortfall::Never(_) => CloudSharingCode::BudgetTooSmall,
            Shortfall::Spent(_) => CloudSharingCode::BudgetSpent,
        };
        let reason = match &short {
            Shortfall::Never(reason) => reason.clone(),
            Shortfall::Spent(reason) => {
                format!("withdrawn from the network, so that nobody is refused halfway: {reason}")
            }
        };
        refusal(code, reason)
    })
}

/// The cloud model `id`, when the connector can offer it now.
pub(crate) async fn offer(
    state: &AppState,
    connector_id: &str,
    id: &str,
) -> Result<(DiscoveredRemoteModel, UpperBound), CloudSharingRefusal> {
    let model = state.remote_providers.model(id).ok_or_else(|| {
        let reason = match state.remote_providers.split_model_id(id) {
            Some((provider, _)) => format!(
                "{} is turned off, or does not list this model now",
                provider.display_name
            ),
            None => format!("no cloud provider has a model {id:?}"),
        };
        refusal(CloudSharingCode::UnknownModel, reason)
    })?;
    let longest = standing(state, connector_id, &model)?;
    room(
        &allowance(state, connector_id, &model.provider_id).await?,
        &longest,
    )?;
    if let Some((_, reason)) = model.unavailable() {
        return Err(refusal(CloudSharingCode::Unavailable, reason));
    }
    Ok((model, longest))
}

/// Why the owner cannot start to share the model `id` now, if so. A budget
/// that is spent, or a provider that is away for a while, does not stand in
/// the way: the model is offered once it can be.
pub(crate) async fn cannot_start(
    state: &AppState,
    connector_id: &str,
    id: &str,
) -> Option<CloudSharingRefusal> {
    offer(state, connector_id, id).await.err().filter(|it| {
        !matches!(
            it.code,
            CloudSharingCode::BudgetSpent | CloudSharingCode::Unavailable
        )
    })
}

fn is_granted(state: &AppState, connector_id: &str, model: &ModelRef) -> bool {
    use crate::contract::model_operations::Capability;
    state.api.access_policy().is_ok_and(|policy| {
        policy
            .decide(&AccessQuery {
                principal: &Principal::Plugin(connector_id.to_owned()),
                model,
                model_exists: true,
                operation: &crate::access::route_names(Capability::ChatGeneration),
            })
            .is_allowed()
    })
}

/// [`offer`], for a model that is granted to the connector.
pub(crate) async fn offer_granted(
    state: &AppState,
    connector_id: &str,
    id: &str,
) -> Result<(DiscoveredRemoteModel, UpperBound), CloudSharingRefusal> {
    let granted = id
        .parse()
        .is_ok_and(|model| is_granted(state, connector_id, &model));
    if !granted {
        let reason = "it is not shared with this connector for chat";
        return Err(refusal(CloudSharingCode::UnknownModel, reason));
    }
    offer(state, connector_id, id).await
}

/// Whether a shared request to the model `id` that already runs may go on:
/// the owner has taken back neither the model, its provider, the notice nor
/// the budget. A budget that ran out does not end it, for its cost is held.
pub(crate) async fn may_go_on(state: &AppState, connector_id: &str, id: &str) -> bool {
    let Ok(connector) = connector(state, connector_id) else {
        return false;
    };
    let Ok(ModelRef::Remote { provider, model }) = id.parse() else {
        return false;
    };
    let asked = ModelRef::Remote {
        provider: provider.clone(),
        model,
    };
    let standing = is_granted(state, connector_id, &asked)
        && (state
            .remote_providers
            .sharing(&provider, &shared_with(connector)))
        .is_some_and(|it| {
            it.is_on
                && leads_back(state, &it).is_none()
                && owner_has_to(state, connector_id, &it).is_none()
        });
    standing
        && allowance(state, connector_id, &provider)
            .await
            .is_ok_and(|allowance| !allowance.is_overdrawn())
}

/// Tells when an answer given here may have changed for another reason than
/// time.
#[derive(Clone)]
pub(crate) struct Changes(Vec<watch::Receiver<u64>>);

impl Changes {
    pub(crate) fn of(state: &AppState) -> Self {
        let policy = state.api.access_policy().map(|policy| policy.subscribe());
        let ledger = (state.api.usage_ledger()).map(|ledger| ledger.subscribe_spending());
        let providers = Ok(state.remote_providers.subscribe());
        Self([policy, ledger, providers].into_iter().flatten().collect())
    }

    /// Signals of a test in place of Pumas's own.
    #[cfg(test)]
    pub(crate) fn from_signals(signals: Vec<watch::Receiver<u64>>) -> Self {
        Self(signals)
    }

    /// Waits for the next one. A source that ended tells nothing more.
    pub(crate) async fn next(&mut self) {
        let mut waits = futures::stream::FuturesUnordered::new();
        for signal in &mut self.0 {
            waits.push(async move {
                if signal.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            });
        }
        if futures::StreamExt::next(&mut waits).await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

/// A bound's cost for the owner.
pub(crate) fn dollars(bound: &UpperBound) -> Option<String> {
    let cost = bound.cost.as_ref().ok()?;
    Some(pumas_library::usage::amount_text(cost.get().into()))
}

/// Every provider that is on, with what sharing its models needs, and every
/// model of theirs with whether it can be shared.
pub(crate) async fn overview(
    state: &AppState,
    connector_id: &str,
) -> Result<(Vec<ConnectorCloudProvider>, Vec<ConnectorCloudModel>), String> {
    let connector = connector(state, connector_id).map_err(|refusal| refusal.reason)?;
    let mut providers = BTreeMap::new();
    for provider in (state.remote_providers).sharing_all(&shared_with(connector)) {
        if !provider.is_on {
            continue;
        }
        let refused = leads_back(state, &provider);
        let budget_missing = budget_missing(state, connector_id, &provider);
        let allowance = match &budget_missing {
            None => allowance(state, connector_id, &provider.id).await.ok(),
            Some(_) => None,
        };
        providers.insert(
            provider.id.clone(),
            (provider, refused, budget_missing, allowance),
        );
    }
    let models = (state.remote_providers.models().into_iter())
        .filter_map(|model| {
            let (_, refused, _, allowance) = providers.get(&model.provider_id)?;
            // One reason for all of a provider's models is said once, there.
            if refused.is_some() {
                return None;
            }
            let longest = longest(state, &model);
            let refusal = match (&longest, allowance) {
                (Err(refusal), _) => Some(refusal.clone()),
                (Ok(longest), Some(allowance)) => room(allowance, longest)
                    .err()
                    .filter(|it| it.code == CloudSharingCode::BudgetTooSmall),
                (Ok(_), None) => None,
            };
            let facts = &model.entry.model;
            Some(ConnectorCloudModel {
                model_id: facts.id.clone(),
                name: facts.name.clone(),
                provider_id: model.provider_id.clone(),
                eligible: refusal.is_none(),
                refusal,
                most_per_request: longest.as_ref().ok().and_then(dollars),
            })
        })
        .collect();
    let providers = providers
        .into_values()
        .map(
            |(provider, refused, budget_missing, _)| ConnectorCloudProvider {
                provider_id: provider.id,
                name: provider.name,
                notice: provider.notice,
                refused: refused.map(|it| it.reason),
                budget_missing: budget_missing.map(|it| it.reason),
            },
        )
        .collect();
    Ok((providers, models))
}

/// Whether shared callers can send the model's tool calls back to it.
fn takes_tools(state: &AppState, model_id: &str) -> bool {
    (state.remote_providers.split_model_id(model_id))
        .and_then(|(manifest, _)| adapter(manifest))
        .is_some_and(|adapter| !adapter.signs_tool_calls())
}

/// What asks the model not to think, when its provider's list says that it can
/// do without.
fn no_thinking(state: &AppState, model: &RemoteModel) -> Map<String, Value> {
    if model.thinking_optional != Some(true) {
        return Map::new();
    }
    (state.remote_providers.split_model_id(&model.id))
        .and_then(|(manifest, _)| manifest.pipeline.request.get(&GatewayEndpointKey::Chat))
        .map(|rules| rules.no_thinking.clone())
        .unwrap_or_default()
}

/// Pumas's own answers for a connector's listener and its supervisor.
pub(crate) struct AppCloudSharing(Weak<AppState>);

impl AppCloudSharing {
    pub(crate) fn new(state: &Arc<AppState>) -> Self {
        Self(Arc::downgrade(state))
    }

    pub(crate) fn of(state: Weak<AppState>) -> Self {
        Self(state)
    }
}

fn shutting_down() -> CloudSharingRefusal {
    refusal(CloudSharingCode::Unavailable, "Pumas is shutting down")
}

impl CloudSharing for AppCloudSharing {
    fn offer(
        &self,
        connector_id: &str,
        model_id: &str,
    ) -> BoxFuture<'static, Result<CloudOffer, CloudSharingRefusal>> {
        let state = self.0.upgrade().ok_or_else(shutting_down);
        let (connector_id, model_id) = (connector_id.to_owned(), model_id.to_owned());
        Box::pin(async move {
            let state = state?;
            let (model, longest) = offer_granted(&state, &connector_id, &model_id).await?;
            let facts = &model.entry.model;
            let takes_tools = takes_tools(&state, &facts.id);
            Ok(CloudOffer {
                context_length: facts.context_length,
                // As `longest` counts an answer.
                most_output: (facts.max_output_tokens.or(facts.context_length)).unwrap_or(0),
                states_output: facts.max_output_tokens.is_some(),
                takes_tools,
                no_thinking: no_thinking(&state, facts),
                most_cost: dollars(&longest),
            })
        })
    }

    fn cannot_start(
        &self,
        connector_id: &str,
        model_id: &str,
    ) -> BoxFuture<'static, Option<CloudSharingRefusal>> {
        let state = self.0.upgrade();
        let (connector_id, model_id) = (connector_id.to_owned(), model_id.to_owned());
        Box::pin(async move {
            match state {
                Some(state) => cannot_start(&state, &connector_id, &model_id).await,
                None => Some(shutting_down()),
            }
        })
    }

    fn may_go_on(&self, connector_id: &str, model_id: &str) -> BoxFuture<'static, bool> {
        let state = self.0.upgrade();
        let (connector_id, model_id) = (connector_id.to_owned(), model_id.to_owned());
        Box::pin(async move {
            match state {
                Some(state) => may_go_on(&state, &connector_id, &model_id).await,
                None => false,
            }
        })
    }

    fn changes(&self) -> Changes {
        self.0
            .upgrade()
            .map_or_else(|| Changes(Vec::new()), |state| Changes::of(&state))
    }
}

#[cfg(all(test, unix))]
#[path = "cloud_sharing_tests.rs"]
mod tests;
