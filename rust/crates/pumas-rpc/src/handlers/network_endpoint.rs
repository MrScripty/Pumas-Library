//! The JSON-RPC methods of network access to the model endpoint (ADR 0020).
//! Every refusal carries a reason, and every answer the state after it.

use super::shared::parse_params;
use crate::contract::{
    NetworkEndpointOutcome, SetNetworkEndpointParams, UseNetworkCertificateParams,
};
use crate::network_listener::NetworkEndpoint;
use crate::server::AppState;
use serde_json::Value;

fn endpoint(state: &AppState) -> pumas_library::Result<&NetworkEndpoint> {
    state.network.get().ok_or_else(|| {
        pumas_library::PumasError::Other("network access is not ready yet; try again".into())
    })
}

async fn answer(
    endpoint: &NetworkEndpoint,
    changed: Result<(), String>,
) -> pumas_library::Result<Value> {
    Ok(serde_json::to_value(NetworkEndpointOutcome {
        success: changed.is_ok(),
        reason: changed.err(),
        status: endpoint.status().await,
    })?)
}

pub(crate) async fn get_network_endpoint(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    answer(endpoint(state)?, Ok(())).await
}

pub(crate) async fn set_network_endpoint(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetNetworkEndpointParams = parse_params("set_network_endpoint", params)?;
    let endpoint = endpoint(state)?;
    let changed = endpoint.set(params.enabled, params.settings).await;
    answer(endpoint, changed).await
}

pub(crate) async fn create_network_certificate(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let endpoint = endpoint(state)?;
    let changed = endpoint.create_certificate().await;
    answer(endpoint, changed).await
}

pub(crate) async fn use_network_certificate(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: UseNetworkCertificateParams = parse_params("use_network_certificate", params)?;
    let endpoint = endpoint(state)?;
    let changed = endpoint
        .use_certificate(&params.certificate_pem, &params.private_key_pem.0)
        .await;
    answer(endpoint, changed).await
}
