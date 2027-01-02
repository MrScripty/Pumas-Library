//! The sharing policy (ADR 0017 section 3): what is shared now, which
//! endpoints may be allowed, and the argument vectors that mirror it.

use super::host::ServedModelFact;
use crate::access::capability_names;
use crate::connector_listener::{ConnectorEndpoint, SharedModel};
use pumas_library::access::{
    AccessPolicy, Grant, GrantRequest, ModelRef, ModelSelector, OperationName, Principal,
};
use pumas_library::connectors::process::{ConnectorSignal, SecretPipes};
use pumas_library::connectors::settings::{ConnectorSettings, PickedModel};
use pumas_library::connectors::template::{render, TemplateValues};
use pumas_library::plugins::connector::{CommandTemplate, ConnectorManifest, StopSignal};
use pumas_library::secret_store::Secret;
use std::collections::{BTreeMap, BTreeSet};

/// The manifest's endpoints that have a gateway route (never `videos`).
pub(super) fn routable_endpoints(manifest: &ConnectorManifest) -> BTreeSet<ConnectorEndpoint> {
    manifest
        .connector
        .endpoints
        .iter()
        .filter_map(|endpoint| ConnectorEndpoint::parse(endpoint.as_str()).ok())
        .collect()
}

/// A model the owner shares: a grant of the connector's principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pick {
    /// The library model id, or the id of the cloud model.
    pub(super) model_id: String,
    pub(super) is_cloud: bool,
    /// The name the network sees.
    pub(super) alias: String,
    /// The endpoints it is shared for, of those the connector can route.
    pub(super) endpoints: BTreeSet<ConnectorEndpoint>,
    operations: Option<BTreeSet<OperationName>>,
}

/// The models that a connector's grants share, in the order the owner chose
/// them.
pub(super) fn picks(grants: &[Grant], routable: &BTreeSet<ConnectorEndpoint>) -> Vec<Pick> {
    let pick = |grant: &Grant| {
        let ModelSelector::Model { model } = &grant.selector else {
            return None;
        };
        let endpoints = routable
            .iter()
            .filter(|endpoint| grant.covers_operation(&capability_names(endpoint.capability())))
            .copied()
            .collect();
        Some(Pick {
            alias: grant.alias.clone().unwrap_or_else(|| default_alias(model)),
            model_id: model.to_string(),
            is_cloud: matches!(model, ModelRef::Remote { .. }),
            endpoints,
            operations: grant.operations.clone(),
        })
    };
    grants.iter().filter_map(pick).collect()
}

/// The library model or the cloud model called `id`.
fn model_ref(id: &str, is_cloud: bool) -> Result<ModelRef, String> {
    let model = match is_cloud {
        true => id.parse(),
        false => ModelRef::local(id),
    };
    match model.map_err(|error| error.to_string())? {
        ModelRef::Local(_) if is_cloud => Err(format!("{id:?} is not the id of a cloud model")),
        model => Ok(model),
    }
}

/// The grant that shares `model` for `endpoints`.
fn grant(
    principal: &Principal,
    model: &PickedModel,
    is_cloud: bool,
    operations: Option<BTreeSet<OperationName>>,
) -> Result<GrantRequest, String> {
    let selector = ModelSelector::Model {
        model: model_ref(&model.model_id, is_cloud)?,
    };
    let mut grant = GrantRequest::new(principal.clone(), selector).with_alias(&model.alias);
    grant.operations = operations;
    Ok(grant)
}

fn operations(endpoints: &[String]) -> Result<BTreeSet<OperationName>, String> {
    endpoints
        .iter()
        .map(|name| OperationName::parse(name).map_err(|error| error.to_string()))
        .collect()
}

/// The models `set_connector_policy` names. The ones of a kind it does not
/// name stay shared.
#[derive(Default)]
pub(super) struct Picked {
    pub(super) library: Option<Vec<PickedModel>>,
    pub(super) cloud: Option<Vec<PickedModel>>,
}

/// The grants that `set_connector_policy` writes: the models it names, or
/// the ones shared now, each for the endpoints it names. Without endpoints a
/// model keeps the ones it is shared for, and a new one gets `allowed`.
pub(super) fn grants(
    principal: &Principal,
    now: &[Pick],
    picked: Picked,
    endpoints: Option<&[String]>,
    allowed: &[String],
) -> Result<Vec<GrantRequest>, String> {
    let or_now = |named: Option<Vec<PickedModel>>, is_cloud: bool| {
        let named = named.unwrap_or_else(|| copies(now, is_cloud));
        named.into_iter().map(move |model| (model, is_cloud))
    };
    let mut aliases = BTreeSet::new();
    or_now(picked.library, false)
        .chain(or_now(picked.cloud, true))
        .map(|(model, is_cloud)| {
            if !aliases.insert(model.alias.clone()) {
                return Err(taken_twice(&model.alias));
            }
            let kept = now.iter().find(|pick| pick.model_id == model.model_id);
            let operations = match (endpoints, kept) {
                (Some(endpoints), _) => Some(operations(endpoints)?),
                (None, Some(pick)) => pick.operations.clone(),
                (None, None) => Some(operations(allowed)?),
            };
            grant(principal, &model, is_cloud, operations)
        })
        .collect()
}

/// The picks of one kind as the settings and the grants name them.
pub(super) fn copies(picks: &[Pick], is_cloud: bool) -> Vec<PickedModel> {
    picks
        .iter()
        .filter(|pick| pick.is_cloud == is_cloud)
        .map(|pick| PickedModel {
            model_id: pick.model_id.clone(),
            alias: pick.alias.clone(),
        })
        .collect()
}

fn taken_twice(alias: &str) -> String {
    format!("the shared name {alias:?} names more than one model; give each its own")
}

/// Turn the models an earlier version kept in the connector's settings into
/// grants, once. A model that cannot be granted is reported and left out; it
/// stays in the file it came from only until the settings are next saved.
pub(super) fn import_picks(
    access: &AccessPolicy,
    principal: &Principal,
    connector_id: &str,
    settings: &ConnectorSettings,
) -> Result<(), String> {
    let allowed = operations(&settings.allowed_endpoints)?;
    let requests = settings
        .picked_models
        .iter()
        .filter_map(
            |model| match grant(principal, model, false, Some(allowed.clone())) {
                Ok(request) => Some(request),
                Err(reason) => {
                    tracing::warn!(
                        connector = connector_id,
                        "a picked model was dropped: {reason}"
                    );
                    None
                }
            },
        )
        .collect();
    access
        .import_model_grants(&format!("connectors/{connector_id}"), principal, requests)
        .map(drop)
        .map_err(|error| error.to_string())
}

/// The name a model is shared under: `alias`, or the default one, or why it
/// cannot be used.
pub(crate) fn shared_name(model: &ModelRef, alias: Option<String>) -> Result<String, String> {
    let alias = alias.unwrap_or_else(|| default_alias(model));
    if !valid_alias(&alias) {
        return Err(format!(
            "the shared name {alias:?} must be 1 to 128 letters, digits, '-', '_', '.' or ':'"
        ));
    }
    Ok(alias)
}

/// What sharing would serve now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Effective {
    /// Picked models a profile serves now, and every picked cloud model:
    /// the listener asks whether one is offered with each use.
    pub(super) shared: Vec<SharedModel>,
    /// The aliases of picked models no profile serves now: the listener
    /// refuses their calls as unavailable for now, not as unknown.
    pub(super) unserved: BTreeMap<String, String>,
    /// Allowed endpoints that a shared model's capabilities give.
    pub(super) endpoints: BTreeSet<ConnectorEndpoint>,
    /// `--slots`: the largest capacity among shared models (1 when unknown),
    /// bounded by the connector's maximum.
    pub(super) slots: Option<u32>,
    /// Calls to cloud models that run at once: the connector's maximum.
    pub(super) cloud_calls: usize,
    pub(super) allow_tools: bool,
    pub(super) vouched_only: bool,
}

impl Effective {
    /// The owner's choices in the connector's argv; a change needs a new
    /// launch. `--slots` is fixed at launch: model loads and unloads only
    /// update the listener, which the connector polls for its model list,
    /// and the listener enforces each model's free slots live.
    pub(super) fn launch_key(&self) -> (Vec<&'static str>, bool, bool) {
        (
            self.endpoints
                .iter()
                .map(|endpoint| endpoint.name())
                .collect(),
            self.allow_tools,
            self.vouched_only,
        )
    }
}

pub(super) fn allow_tools(manifest: &ConnectorManifest, settings: &ConnectorSettings) -> bool {
    manifest
        .connector
        .controls
        .allow_tools
        .as_ref()
        .is_some_and(|control| settings.controls.allow_tools.unwrap_or(control.default))
}

pub(super) fn vouched_only(manifest: &ConnectorManifest, settings: &ConnectorSettings) -> bool {
    manifest
        .connector
        .controls
        .vouched_only
        .as_ref()
        .is_some_and(|control| settings.controls.vouched_only.unwrap_or(control.default))
}

pub(super) fn effective(
    manifest: &ConnectorManifest,
    settings: &ConnectorSettings,
    picks: &[Pick],
    served: &[ServedModelFact],
) -> Effective {
    let mut shared = Vec::new();
    let mut unserved = BTreeMap::new();
    let mut slots: Option<u32> = None;
    let concurrency = manifest.connector.controls.concurrency.as_ref();
    let max = concurrency.map(|control| control.max);
    for pick in picks {
        let fact = (served.iter())
            .find(|fact| fact.model_id == pick.model_id)
            .filter(|fact| leads_back(manifest, settings, fact).is_none());
        if pick.is_cloud {
            shared.push(SharedModel {
                alias: pick.alias.clone(),
                served_id: pick.model_id.clone(),
                model_id: pick.model_id.clone(),
                endpoints: pick.endpoints.clone(),
                is_cloud: true,
            });
            let calls = max.unwrap_or(1);
            slots = Some(slots.map_or(calls, |slots| slots.max(calls)));
        } else if let Some(fact) = fact {
            shared.push(SharedModel {
                alias: pick.alias.clone(),
                served_id: fact.served_id.clone(),
                model_id: fact.model_id.clone(),
                endpoints: pick.endpoints.clone(),
                is_cloud: false,
            });
            let capacity = fact.slots.unwrap_or(1).max(1);
            slots = Some(slots.map_or(capacity, |slots| slots.max(capacity)));
        } else {
            unserved.insert(pick.alias.clone(), pick.model_id.clone());
        }
    }
    // Sharing starts with zero served models (owner decision 2026-12-17):
    // the allowed endpoints do not depend on what is loaded now, and the
    // listener narrows each model's capabilities itself.
    let routable = routable_endpoints(manifest);
    let endpoints = settings
        .allowed_endpoints
        .iter()
        .filter_map(|name| ConnectorEndpoint::parse(name).ok())
        .filter(|endpoint| routable.contains(endpoint))
        .collect();
    Effective {
        shared,
        unserved,
        endpoints,
        slots: match (slots, max) {
            (Some(slots), Some(max)) => Some(slots.min(max)),
            (slots, _) => slots,
        },
        cloud_calls: max.unwrap_or(1).max(1) as usize,
        allow_tools: allow_tools(manifest, settings),
        vouched_only: vouched_only(manifest, settings),
    }
}

/// Why a library model that an external profile serves is not shared: a
/// request would go round, back to this Pumas or to the connector's own
/// network. Only addresses are compared; what stands behind one that is
/// neither cannot be told.
fn leads_back(
    manifest: &ConnectorManifest,
    settings: &ConnectorSettings,
    fact: &ServedModelFact,
) -> Option<String> {
    let network = &manifest.connector.network;
    if fact.is_this_pumas {
        return Some(
            "its profile's address is this Pumas itself, so a request could go round in a loop"
                .into(),
        );
    }
    let endpoint = url::Url::parse(fact.endpoint.as_deref()?).ok()?;
    let enrolled = settings.enrolment.as_ref().map(|it| &*it.server);
    [Some(&*network.default_server), enrolled]
        .into_iter()
        .flatten()
        .filter_map(|server| url::Url::parse(server).ok())
        .any(|server| leads_to(&endpoint, &server))
        .then(|| {
            format!(
                "its profile's address belongs to {}, so a request could go round in a loop",
                network.display_name
            )
        })
}

/// Whether `endpoint` is at the site of `server`. An address without a name
/// can hold other programs too, so there the port tells.
fn leads_to(endpoint: &url::Url, server: &url::Url) -> bool {
    match (endpoint.host(), server.host()) {
        (Some(url::Host::Domain(host)), Some(url::Host::Domain(site))) if site != "localhost" => {
            pumas_library::remote_providers::same_site(host, site)
        }
        (host, site) => {
            host == site && endpoint.port_or_known_default() == server.port_or_known_default()
        }
    }
}

/// Every endpoint the manifest declares, with why it cannot be allowed. A
/// model served later may bring a capability, so only an endpoint without a
/// gateway route (never `videos`) is ineligible.
pub(super) fn endpoint_eligibility(manifest: &ConnectorManifest) -> Vec<(String, Option<String>)> {
    manifest
        .connector
        .endpoints
        .iter()
        .map(|declared| {
            let reason = ConnectorEndpoint::parse(declared.as_str())
                .err()
                .map(|error| error.reason().to_owned());
            (declared.as_str().to_owned(), reason)
        })
        .collect()
}

/// The name a model is shared under when the owner gives none: the last
/// part of its id, so neither the library layout nor the provider is
/// disclosed.
pub(super) fn default_alias(model: &ModelRef) -> String {
    let id = match model {
        ModelRef::Local(id) => id,
        ModelRef::Remote { model, .. } => model,
    };
    id.rsplit('/').next().unwrap_or(id).to_owned()
}

fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 128
        && alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// The picks of one kind, or why they are refused. A cloud model without a
/// name gets one that no other pick has, those `beside` included: the same
/// model can come from two providers.
pub(super) fn validate_picks(
    picks: &[crate::contract::ConnectorModelPick],
    is_cloud: bool,
    beside: &[PickedModel],
) -> Result<Vec<PickedModel>, String> {
    let given = picks.iter().filter_map(|pick| pick.alias.as_deref());
    let beside = beside.iter().map(|model| &*model.alias);
    let taken: BTreeSet<&str> = given.chain(beside).collect();
    let mut aliases = BTreeSet::new();
    let mut models = BTreeSet::new();
    let mut out = Vec::new();
    for pick in picks {
        let model_id = pick.model_id.trim();
        if model_id.is_empty() {
            return Err("a picked model needs its model id".into());
        }
        if !models.insert(model_id.to_owned()) {
            return Err(format!("{model_id} is picked twice"));
        }
        let mut alias = shared_name(&model_ref(model_id, is_cloud)?, pick.alias.clone())?;
        if is_cloud && pick.alias.is_none() {
            let is_free = |name: &str| !taken.contains(name) && !aliases.contains(name);
            alias = std::iter::once(alias.clone())
                .chain((2..).map(|number| format!("{alias}-{number}")))
                .find(|name| is_free(name))
                .unwrap_or(alias);
        }
        if !aliases.insert(alias.clone()) {
            return Err(taken_twice(&alias));
        }
        out.push(PickedModel {
            model_id: model_id.to_owned(),
            alias,
        });
    }
    Ok(out)
}

/// The endpoint names, or why one is refused (`videos` always is).
pub(super) fn validate_endpoints(
    manifest: &ConnectorManifest,
    names: &[String],
) -> Result<Vec<String>, String> {
    let routable = routable_endpoints(manifest);
    let mut out = BTreeSet::new();
    for name in names {
        let endpoint = ConnectorEndpoint::parse(name).map_err(|error| error.reason().to_owned())?;
        if !routable.contains(&endpoint) {
            return Err(format!(
                "{} does not relay {}",
                manifest.display_name,
                endpoint.name()
            ));
        }
        out.insert(endpoint.name().to_owned());
    }
    Ok(out.into_iter().collect())
}

/// The argv a command's secrets add, and the pipes that carry them, in the
/// order the command names them. `{fd}` renders to where the child reads
/// each one: a descriptor number from 3 (macOS and Linux) or the inherited
/// read handle's value (Windows).
pub(super) fn secret_delivery(
    manifest: &ConnectorManifest,
    command: &CommandTemplate,
    values: &BTreeMap<&str, Secret>,
) -> Result<(Vec<String>, SecretPipes), String> {
    let mut delivered = Vec::with_capacity(command.secrets.len());
    for id in &command.secrets {
        let secret = manifest
            .secret(id)
            .ok_or_else(|| format!("the manifest declares no secret {id:?}"))?;
        let value = values
            .get(id.as_str())
            .ok_or_else(|| format!("the secret {id:?} is not available for this command"))?;
        delivered.push((secret, value.clone()));
    }
    let pipes = SecretPipes::new(delivered.iter().map(|(_, value)| value.clone()).collect())
        .map_err(|error| {
            format!("Pumas could not make the pipes for the connector's secrets: {error}")
        })?;
    let mut args = Vec::new();
    for ((secret, _), fd) in delivered.iter().zip(pipes.child_numbers()) {
        args.extend(render(
            &secret.deliver.fd,
            &TemplateValues {
                fd: Some(fd),
                ..Default::default()
            },
        )?);
    }
    Ok((args, pipes))
}

/// The list values a command may use.
pub(super) fn list_values(effective: &Effective) -> (Vec<String>, Vec<String>) {
    (
        effective
            .shared
            .iter()
            .map(|model| model.alias.clone())
            .collect(),
        effective
            .endpoints
            .iter()
            .map(|endpoint| endpoint.name().to_owned())
            .collect(),
    )
}

/// `run`'s argv after its template: the event stream and the controls.
pub(super) fn run_extra_args(
    manifest: &ConnectorManifest,
    effective: &Effective,
) -> Result<Vec<String>, String> {
    let connector = &manifest.connector;
    let mut args = connector.events.args.clone();
    if effective.vouched_only {
        if let Some(control) = &connector.controls.vouched_only {
            args.extend(control.args.iter().cloned());
        }
    }
    if effective.allow_tools {
        if let Some(control) = &connector.controls.allow_tools {
            args.extend(control.args.iter().cloned());
        }
    }
    if let (Some(control), Some(slots)) = (&connector.controls.concurrency, effective.slots) {
        args.extend(render(
            &control.args,
            &TemplateValues {
                concurrency: Some(slots),
                ..Default::default()
            },
        )?);
    }
    Ok(args)
}

/// Every library model with whether the owner can pick it, and why not
/// (issue #347). A served model offers its live capabilities; any other
/// what its own record declares (task or modalities). A model is eligible when it offers an endpoint the connector can
/// route; when the owner has allowed endpoints, it must offer one of those.
pub(super) fn model_eligibility(
    manifest: &ConnectorManifest,
    settings: &ConnectorSettings,
    library: &[super::host::LibraryModelFact],
    served: &[ServedModelFact],
) -> Vec<(String, Option<String>)> {
    let routable = routable_endpoints(manifest);
    let allowed: BTreeSet<ConnectorEndpoint> = settings
        .allowed_endpoints
        .iter()
        .filter_map(|name| ConnectorEndpoint::parse(name).ok())
        .collect();
    let names = |set: &BTreeSet<ConnectorEndpoint>| {
        set.iter()
            .map(|endpoint| endpoint.name())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut ids: Vec<(&str, BTreeSet<ConnectorEndpoint>, &str)> = Vec::new();
    for fact in served {
        ids.push((
            fact.model_id.as_str(),
            fact.endpoints.clone(),
            "is served with",
        ));
    }
    for model in library {
        if !ids.iter().any(|(id, _, _)| *id == model.model_id) {
            ids.push((
                model.model_id.as_str(),
                model.endpoints.clone(),
                "can offer",
            ));
        }
    }
    ids.sort_by(|a, b| a.0.cmp(b.0));
    ids.into_iter()
        .map(|(id, offers, verb)| {
            let shareable: BTreeSet<_> = offers.intersection(&routable).copied().collect();
            let loops = (served.iter().find(|fact| fact.model_id == id))
                .and_then(|fact| leads_back(manifest, settings, fact));
            let reason = if loops.is_some() {
                loops
            } else if shareable.is_empty() {
                Some(if offers.is_empty() {
                    "its record declares no task or modalities that map to an endpoint a connector shares".to_string()
                } else {
                    format!(
                        "it {verb} {}, which this connector does not share",
                        names(&offers)
                    )
                })
            } else if !allowed.is_empty() && shareable.is_disjoint(&allowed) {
                Some(format!(
                    "it {verb} {}, and none is an allowed endpoint ({})",
                    names(&shareable),
                    names(&allowed)
                ))
            } else {
                None
            };
            (id.to_owned(), reason)
        })
        .collect()
}

/// How a stop reaches the connector on a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopDelivery {
    /// Send this signal or console event.
    Signal(ConnectorSignal),
    /// End the connector's process tree at once.
    Kill,
}

/// How `stop` reaches the connector: its signal on macOS and Linux, its
/// console event on Windows. A stop that names no Windows event (an abort,
/// which the manifest refuses one) ends the tree there, since Windows has no
/// signal to send.
pub(super) fn stop_delivery(stop: &StopSignal, windows: bool) -> StopDelivery {
    if !windows {
        return StopDelivery::Signal(stop.signal.into());
    }
    match stop.windows_event {
        Some(event) => StopDelivery::Signal(event.into()),
        None => StopDelivery::Kill,
    }
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[test]
    fn a_drain_is_its_signal_off_windows_and_its_console_event_on_windows() {
        let drain: StopSignal = serde_json::from_value(serde_json::json!({
            "signal": "SIGTERM",
            "windowsEvent": "CTRL_BREAK_EVENT"
        }))
        .unwrap();
        assert_eq!(
            stop_delivery(&drain, false),
            StopDelivery::Signal(ConnectorSignal::Term)
        );
        assert_eq!(
            stop_delivery(&drain, true),
            StopDelivery::Signal(ConnectorSignal::CtrlBreak)
        );
    }

    #[test]
    fn an_abort_ends_the_tree_on_windows() {
        let abort: StopSignal =
            serde_json::from_value(serde_json::json!({"signal": "SIGINT"})).unwrap();
        assert_eq!(
            stop_delivery(&abort, false),
            StopDelivery::Signal(ConnectorSignal::Int)
        );
        assert_eq!(stop_delivery(&abort, true), StopDelivery::Kill);
    }
}
