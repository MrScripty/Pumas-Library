//! The access policy's JSON-RPC methods (ADR 0018 section 6). Every refusal
//! carries a reason.

use super::shared::parse_params;
use crate::contract::model_operations::Capability;
use crate::contract::{
    AccessGrant, AccessGrantOutcome, AccessPolicyOutcome, AccessPrincipal, AccessSettingsOutcome,
    CheckAccessOutcome, CheckAccessParams, CreateEndpointKeyParams, EndpointKeyOutcome,
    EndpointKeyParams, RemoveAccessGrantParams, SetAccessGrantParams, SetAccessSettingsParams,
};
use crate::server::AppState;
use pumas_library::access::{
    AccessError, AccessPolicy, AccessQuery, Decision, Grant, GrantRequest, IssuedEndpointKey,
    ModelRef, ModelSelector, OperationName, Principal,
};
use serde::Serialize;
use serde_json::Value;

/// Policy work reads and writes a file, so it runs off the async runtime.
async fn on_policy<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&AccessPolicy) -> Result<T, AccessError> + Send + 'static,
) -> pumas_library::Result<Result<T, AccessError>> {
    let policy = state.api.access_policy()?;
    tokio::task::spawn_blocking(move || work(&policy))
        .await
        .map_err(|error| pumas_library::PumasError::Other(error.to_string()))
}

fn answer(outcome: impl Serialize) -> pumas_library::Result<Value> {
    Ok(serde_json::to_value(outcome)?)
}

pub(crate) async fn get_access_policy(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let snapshot = state.api.access_policy()?.snapshot();
    let mut principals = vec![AccessPrincipal {
        principal: Principal::Owner,
        name: "Owner".into(),
        shares_by_name: false,
    }];
    principals.extend(
        state
            .plugin_registry
            .connectors()
            .map(|manifest| AccessPrincipal {
                principal: Principal::Plugin(manifest.id.clone()),
                name: manifest.display_name.clone(),
                shares_by_name: true,
            }),
    );
    principals.extend(
        snapshot
            .keys
            .iter()
            .filter(|key| key.revoked_at.is_none())
            .map(|key| AccessPrincipal {
                principal: Principal::EndpointKey(key.id.clone()),
                name: key.label.clone(),
                shares_by_name: false,
            }),
    );
    answer(AccessPolicyOutcome {
        success: true,
        principals,
        grants: snapshot.grants.into_iter().map(AccessGrant::from).collect(),
        keys: snapshot.keys,
        require_endpoint_key: snapshot.require_endpoint_key,
        operations: operations_once(),
        unavailable_reason: snapshot.unavailable,
    })
}

/// Each operation once, by the name of its own. A grant may also name an
/// OpenAI endpoint, which would be the same operation a second time here.
fn operations_once() -> std::collections::BTreeSet<OperationName> {
    Capability::ALL
        .into_iter()
        .filter_map(|capability| OperationName::parse(super::capability_name(capability)).ok())
        .collect()
}

fn is_connector(state: &AppState, principal: &Principal) -> bool {
    matches!(principal, Principal::Plugin(id)
        if state.plugin_registry.connectors().any(|manifest| manifest.id == *id))
}

/// The grant to set, or why it is refused.
async fn grant_request(
    state: &AppState,
    params: SetAccessGrantParams,
) -> Result<GrantRequest, String> {
    if let Some(unknown) = params.operations.as_ref().and_then(|named| {
        let known = crate::access::operation_names();
        named.iter().find(|name| !known.contains(name)).cloned()
    }) {
        return Err(format!(
            "{unknown} is not an operation; use one of: {}",
            crate::access::operation_names()
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let alias = if is_connector(state, &params.principal) {
        // Strangers call through a connector, so each model is chosen and
        // named by the owner.
        match &params.selector {
            ModelSelector::Model { model } => {
                if let (ModelRef::Remote { .. }, Principal::Plugin(connector)) =
                    (model, &params.principal)
                {
                    let id = model.to_string();
                    let refusal = super::cloud_sharing::cannot_start(state, connector, &id);
                    if let Some(refusal) = refusal.await {
                        return Err(format!("{id} cannot be shared: {}", refusal.reason));
                    }
                }
                Some(crate::connector_supervisor::shared_name(
                    model,
                    params.alias,
                )?)
            }
            _ => {
                return Err("a connector shares models one by one, each under its own name".into())
            }
        }
    } else if params.alias.is_some() {
        return Err("only a connector's models are shared under another name".into());
    } else {
        None
    };
    Ok(GrantRequest {
        principal: params.principal,
        selector: params.selector,
        operations: params.operations,
        alias,
    })
}

pub(crate) async fn set_access_grant(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetAccessGrantParams = parse_params("set_access_grant", params)?;
    let request = match grant_request(state, params).await {
        Ok(request) => request,
        Err(reason) => return answer(grant_refused(reason)),
    };
    grant_changed(on_policy(state, move |policy| policy.set_grant(request)).await?)
}

pub(crate) async fn remove_access_grant(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: RemoveAccessGrantParams = parse_params("remove_access_grant", params)?;
    grant_changed(on_policy(state, move |policy| policy.remove_grant(&params.grant_id)).await?)
}

fn grant_refused(reason: String) -> AccessGrantOutcome {
    AccessGrantOutcome {
        success: false,
        grant: None,
        reason: Some(reason),
    }
}

fn grant_changed(changed: Result<Grant, AccessError>) -> pumas_library::Result<Value> {
    answer(match changed {
        Ok(grant) => AccessGrantOutcome {
            success: true,
            grant: Some(grant.into()),
            reason: None,
        },
        Err(error) => grant_refused(error.to_string()),
    })
}

pub(crate) async fn check_access(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: CheckAccessParams = parse_params("check_access", params)?;
    let model_exists = match &params.model_id {
        ModelRef::Local(id) => state.api.model_library().get_model(id).await?.is_some(),
        ModelRef::Remote { .. } => state
            .remote_providers
            .model(&params.model_id.to_string())
            .is_some(),
    };
    let operation = params
        .operation
        .map(crate::access::equivalent_names)
        .unwrap_or_default();
    let decision = state.api.access_policy()?.decide(&AccessQuery {
        principal: &params.principal,
        model: &params.model_id,
        model_exists,
        operation: &operation,
    });
    answer(match decision {
        Decision::Allow { grant } => CheckAccessOutcome {
            success: true,
            allowed: true,
            grant_id: Some(grant),
            code: None,
            reason: None,
        },
        Decision::Deny(denial) => CheckAccessOutcome {
            success: true,
            allowed: false,
            grant_id: None,
            code: Some(denial.code),
            reason: Some(denial.reason),
        },
    })
}

pub(crate) async fn set_access_settings(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetAccessSettingsParams = parse_params("set_access_settings", params)?;
    let changed = on_policy(state, move |policy| match params.require_endpoint_key {
        Some(required) => policy.set_require_endpoint_key(required),
        None => Ok(()),
    })
    .await?;
    answer(AccessSettingsOutcome {
        success: changed.is_ok(),
        require_endpoint_key: state.api.access_policy()?.snapshot().require_endpoint_key,
        reason: changed.err().map(|error| error.to_string()),
    })
}

fn issued(result: Result<IssuedEndpointKey, AccessError>) -> pumas_library::Result<Value> {
    answer(match result {
        Ok(issued) => EndpointKeyOutcome {
            success: true,
            key: Some(issued.record),
            value: Some(issued.key.expose().to_owned()),
            reason: None,
        },
        Err(error) => key_refused(&error),
    })
}

fn key_refused(error: &AccessError) -> EndpointKeyOutcome {
    EndpointKeyOutcome {
        success: false,
        key: None,
        value: None,
        reason: Some(error.to_string()),
    }
}

pub(crate) async fn create_endpoint_key(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: CreateEndpointKeyParams = parse_params("create_endpoint_key", params)?;
    issued(
        state
            .api
            .access_policy()?
            .create_endpoint_key(&params.label, params.user.as_deref())
            .await,
    )
}

pub(crate) async fn rotate_endpoint_key(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: EndpointKeyParams = parse_params("rotate_endpoint_key", params)?;
    issued(
        state
            .api
            .access_policy()?
            .rotate_endpoint_key(&params.key_id)
            .await,
    )
}

pub(crate) async fn revoke_endpoint_key(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: EndpointKeyParams = parse_params("revoke_endpoint_key", params)?;
    let revoked = state
        .api
        .access_policy()?
        .revoke_endpoint_key(&params.key_id)
        .await;
    if revoked.is_ok() {
        state.request_scheduler.forget_key(&params.key_id);
    }
    answer(match revoked {
        Ok(revoked) => EndpointKeyOutcome {
            success: true,
            key: Some(revoked.record),
            value: None,
            reason: revoked.not_removed.map(|reason| {
                format!("the key is revoked, but its value is still in the OS keychain: {reason}")
            }),
        },
        Err(error) => key_refused(&error),
    })
}
