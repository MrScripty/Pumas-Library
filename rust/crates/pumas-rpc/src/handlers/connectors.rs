//! Connector JSON-RPC methods and the `/events/connector-updates` stream
//! (ADR 0017 section 6). Every refusal carries a reason.

use super::shared::parse_params;
use crate::connector_supervisor::{Command, ConnectorSupervisor};
use crate::contract::{
    AcceptConnectorNoticeParams, ConnectorCloudModelsOutcome, ConnectorCommandOutcome,
    ConnectorIdParams, ConnectorStatusOutcome, ConnectorStatusParams, ConnectorVersionsParams,
    InstallConnectorParams, ReadConnectorEnrollmentCodeParams, SetConnectorPolicyParams,
    SetConnectorSharingParams, StartConnectorEnrollmentParams,
};
use crate::server::AppState;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde_json::Value;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::broadcast;

fn supervisor(state: &AppState) -> Result<&ConnectorSupervisor, Box<ConnectorCommandOutcome>> {
    state.connectors.get().ok_or_else(|| {
        Box::new(ConnectorCommandOutcome::refused(
            "the connector supervisor has not started yet",
            None,
        ))
    })
}

fn answer(outcome: ConnectorCommandOutcome) -> pumas_library::Result<Value> {
    Ok(serde_json::to_value(outcome)?)
}

async fn run(
    state: &AppState,
    connector_id: &str,
    command: Command,
) -> pumas_library::Result<Value> {
    match supervisor(state) {
        Ok(supervisor) => answer(supervisor.command(connector_id, command).await),
        Err(refusal) => answer(*refusal),
    }
}

pub(crate) async fn get_connector_status(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorStatusParams = if params.is_null() {
        ConnectorStatusParams::default()
    } else {
        parse_params("get_connector_status", params)?
    };
    let supervisor = match supervisor(state) {
        Ok(supervisor) => supervisor,
        Err(refusal) => return answer(*refusal),
    };
    let statuses = match params.connector_id {
        None => supervisor.statuses(),
        Some(id) => match supervisor.status(&id) {
            Some(status) => vec![status],
            None => {
                return answer(ConnectorCommandOutcome::refused(
                    format!("no connector plugin is named {id:?}"),
                    None,
                ))
            }
        },
    };
    Ok(serde_json::to_value(ConnectorStatusOutcome::new(statuses))?)
}

pub(crate) async fn install_connector(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: InstallConnectorParams = parse_params("install_connector", params)?;
    run(
        state,
        &params.connector_id,
        Command::Install {
            version: params.version,
            source: params.source,
        },
    )
    .await
}

pub(crate) async fn restore_connector_install(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorIdParams = parse_params("restore_connector_install", params)?;
    run(state, &params.connector_id, Command::RestoreInstall).await
}

pub(crate) async fn list_connector_versions(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorVersionsParams = parse_params("list_connector_versions", params)?;
    match supervisor(state) {
        Ok(supervisor) => Ok(serde_json::to_value(
            supervisor
                .versions(&params.connector_id, params.force_refresh)
                .await,
        )?),
        Err(refusal) => answer(*refusal),
    }
}

/// The cloud models the owner can share through a connector, each with why
/// not, and what their providers need first.
pub(crate) async fn list_connector_cloud_models(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorIdParams = parse_params("list_connector_cloud_models", params)?;
    let (reason, (providers, models)) =
        match super::cloud_sharing::overview(state, &params.connector_id).await {
            Ok(overview) => (None, overview),
            Err(reason) => (Some(reason), Default::default()),
        };
    Ok(serde_json::to_value(ConnectorCloudModelsOutcome {
        success: reason.is_none(),
        reason,
        providers,
        models,
    })?)
}

/// What the text entered as an enrolment code is, before it is used.
pub(crate) async fn read_connector_enrollment_code(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ReadConnectorEnrollmentCodeParams =
        parse_params("read_connector_enrollment_code", params)?;
    match supervisor(state) {
        Ok(supervisor) => Ok(serde_json::to_value(supervisor.read_code(
            &params.connector_id,
            &params.invite_code,
            params.server.as_deref(),
        ))?),
        Err(refusal) => answer(*refusal),
    }
}

pub(crate) async fn start_connector_enrollment(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: StartConnectorEnrollmentParams =
        parse_params("start_connector_enrollment", params)?;
    run(
        state,
        &params.connector_id,
        Command::StartEnrollment {
            invite_code: params.invite_code,
            server: params.server,
        },
    )
    .await
}

pub(crate) async fn cancel_connector_enrollment(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorIdParams = parse_params("cancel_connector_enrollment", params)?;
    run(state, &params.connector_id, Command::CancelEnrollment).await
}

pub(crate) async fn accept_connector_notice(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: AcceptConnectorNoticeParams = parse_params("accept_connector_notice", params)?;
    run(
        state,
        &params.connector_id,
        Command::AcceptNotice {
            version: params.version,
        },
    )
    .await
}

pub(crate) async fn set_connector_sharing(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetConnectorSharingParams = parse_params("set_connector_sharing", params)?;
    run(
        state,
        &params.connector_id,
        Command::SetSharing {
            enabled: params.enabled,
            abort: params.abort,
        },
    )
    .await
}

pub(crate) async fn set_connector_policy(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetConnectorPolicyParams = parse_params("set_connector_policy", params)?;
    let id = params.connector_id.clone();
    run(state, &id, Command::SetPolicy(Box::new(params))).await
}

pub(crate) async fn remove_connector_enrollment(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: ConnectorIdParams = parse_params("remove_connector_enrollment", params)?;
    run(state, &params.connector_id, Command::RemoveEnrollment).await
}

fn status_event(status: &crate::contract::ConnectorStatus) -> Event {
    match serde_json::to_string(status) {
        Ok(payload) => Event::default().event("connector-update").data(payload),
        Err(_) => Event::default()
            .event("connector-error")
            .data(r#"{"reason":"a connector status did not encode"}"#),
    }
}

/// `/events/connector-updates`: every connector's status on connect, then
/// each change. A subscriber that falls behind gets every status again.
pub(crate) async fn handle_connector_update_events(State(state): State<Arc<AppState>>) -> Response {
    let shutdown = state.shutdown_request.clone();
    let Some(supervisor) = state.connectors.get().cloned() else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "the connector supervisor has not started yet",
        )
            .into_response();
    };
    let receiver = supervisor.subscribe();
    let initial: Vec<_> = supervisor.statuses();
    let first = futures::stream::iter(
        initial
            .iter()
            .map(|status| Ok::<_, Infallible>(status_event(status)))
            .collect::<Vec<_>>(),
    );
    let changes = futures::stream::unfold(
        (receiver, supervisor),
        |(mut receiver, supervisor)| async move {
            match receiver.recv().await {
                Ok(status) => Some((vec![Ok(status_event(&status))], (receiver, supervisor))),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let all = supervisor
                        .statuses()
                        .iter()
                        .map(|status| Ok(status_event(status)))
                        .collect();
                    Some((all, (receiver, supervisor)))
                }
                Err(broadcast::error::RecvError::Closed) => None,
            }
        },
    )
    .flat_map(futures::stream::iter);
    let stream = first
        .chain(changes)
        .take_until(shutdown.requested())
        .boxed();
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
