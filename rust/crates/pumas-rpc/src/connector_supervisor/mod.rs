//! The connector supervisor (ADR 0017 sections 2, 3, 5 and 7).
//!
//! One actor task per connector plugin owns everything about it: its
//! install, enrolment, settings, the connector listener and the connector
//! process. JSON-RPC handlers send it commands and read the status it
//! publishes; nothing else changes its state.
//!
//! - **Install** builds a development source with the `source_build`
//!   installer (`pumas_app_manager::source_build`).
//! - **Enrolment** checks the secret store before the enrolment code is used, runs
//!   `enroll` against a listener, shows the `confirm` code, and keeps the
//!   `box_token` of the `enrolled` line only in the secret store (or, if the
//!   store fails after enrolment, in memory for this session, with that
//!   reason).
//! - **Sharing** starts when every condition holds, and the status names
//!   each one that does not. Every launch opens a listener with a new key,
//!   runs `configure` against it, then `run`. Secrets travel on pipes.
//! - **Live model list.** When the shared models being served change, only
//!   the listener is updated, from the serving-status update stream. The
//!   connector polls the listener's `/v1/models` (`--rescan-every`, 30 s by
//!   default; Community Tokens ADR 0030) and is not restarted or signalled.
//! - **Events** are decoded at the boundary and mapped onto the closed state
//!   set. Exits are restarted with backoff unless the manifest calls them
//!   terminal.
//! - **Stop** closes listener admission, waits for shared calls in flight,
//!   then sends the drain: the manifest's signal on macOS and Linux, its
//!   console event (`CTRL_BREAK_EVENT` to the connector's own process group)
//!   on Windows. An abort sends the abort signal at once, or on Windows ends
//!   the process tree. Either way, if the connector has not exited 10
//!   seconds after, Pumas stops its tree (SIGTERM to the group, then SIGKILL;
//!   on Windows the Job ends); a drain stopped this way reports
//!   `killed_at_stop_bound`.

mod actor;
mod child;
mod host;
mod policy;

#[cfg(all(test, unix))]
mod tests;

#[cfg(all(test, unix))]
pub(crate) use host::ServedModelFact;
pub(crate) use host::{AppConnectorHost, ConnectorHost};

use crate::contract::{ConnectorCommandOutcome, ConnectorStatus, SetConnectorPolicyParams};
use pumas_app_manager::source_build::HostTools;
use pumas_library::plugins::PluginRegistry;
use pumas_library::secret_store::SecretStore;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// What the supervisor is built from.
pub(crate) struct SupervisorConfig {
    /// `<launcher data>/connectors`; each connector gets `<id>/` inside.
    pub(crate) connectors_dir: PathBuf,
    pub(crate) registry: Arc<PluginRegistry>,
    pub(crate) secrets: SecretStore,
    pub(crate) tools: HostTools,
}

/// A command to one connector's actor.
pub(crate) enum Command {
    Install,
    StartEnrollment {
        invite_code: String,
        server: Option<String>,
    },
    CancelEnrollment,
    AcceptNotice {
        version: String,
    },
    SetSharing {
        enabled: bool,
        abort: bool,
    },
    SetPolicy(Box<SetConnectorPolicyParams>),
    RemoveEnrollment,
}

struct Request {
    command: Command,
    reply: oneshot::Sender<ConnectorCommandOutcome>,
}

struct ActorHandle {
    requests: mpsc::UnboundedSender<actor::Message>,
    status: watch::Receiver<ConnectorStatus>,
    /// Set at quit, so a host read in flight does not hold up the stop.
    stopping: watch::Sender<bool>,
}

/// The supervisor: one actor per connector plugin.
#[derive(Clone)]
pub(crate) struct ConnectorSupervisor {
    actors: Arc<BTreeMap<String, ActorHandle>>,
    updates: broadcast::Sender<ConnectorStatus>,
}

impl ConnectorSupervisor {
    /// Start an actor for every connector in the registry. Each first runs
    /// the stale-instance scan for its instance.
    pub(crate) fn start(config: SupervisorConfig, host: Arc<dyn ConnectorHost>) -> Self {
        let (updates, _) = broadcast::channel(64);
        let mut actors = BTreeMap::new();
        for manifest in config.registry.connectors() {
            let (stopping, stop) = watch::channel(false);
            let (requests, status) = actor::spawn(
                manifest.clone(),
                config.connectors_dir.join(&manifest.id),
                host.clone(),
                config.secrets.clone(),
                config.tools.clone(),
                updates.clone(),
                stop,
            );
            actors.insert(
                manifest.id.clone(),
                ActorHandle {
                    requests,
                    status,
                    stopping,
                },
            );
        }
        Self {
            actors: Arc::new(actors),
            updates,
        }
    }

    /// Every connector's status, in id order.
    pub(crate) fn statuses(&self) -> Vec<ConnectorStatus> {
        self.actors
            .values()
            .map(|actor| actor.status.borrow().clone())
            .collect()
    }

    pub(crate) fn status(&self, connector_id: &str) -> Option<ConnectorStatus> {
        self.actors
            .get(connector_id)
            .map(|actor| actor.status.borrow().clone())
    }

    /// Status changes from now on.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ConnectorStatus> {
        self.updates.subscribe()
    }

    /// Run `command` on `connector_id` and answer with its outcome.
    pub(crate) async fn command(
        &self,
        connector_id: &str,
        command: Command,
    ) -> ConnectorCommandOutcome {
        let Some(actor) = self.actors.get(connector_id) else {
            return ConnectorCommandOutcome::refused(
                format!(
                    "no connector plugin is named {connector_id:?}; the connectors are: {}",
                    self.actors.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
                None,
            );
        };
        let (reply, answer) = oneshot::channel();
        if actor
            .requests
            .send(actor::Message::Request(Request { command, reply }))
            .is_err()
        {
            return ConnectorCommandOutcome::refused(
                "the connector supervisor has stopped because Pumas is shutting down",
                None,
            );
        }
        answer.await.unwrap_or_else(|_| {
            ConnectorCommandOutcome::refused(
                "the connector supervisor stopped before answering because Pumas is shutting down",
                None,
            )
        })
    }

    /// Quit: drain every running connector and wait for it to exit.
    pub(crate) async fn shutdown(&self) {
        let waits = self.actors.values().map(|actor| {
            let (done, wait) = oneshot::channel();
            actor.stopping.send_replace(true);
            let sent = actor.requests.send(actor::Message::Shutdown(done)).is_ok();
            async move {
                if sent {
                    let _ = wait.await;
                }
            }
        });
        futures::future::join_all(waits).await;
    }
}

/// The server's slot for the supervisor, filled once the server state
/// exists (the supervisor's host refers back to that state).
#[derive(Clone, Default)]
pub(crate) struct ConnectorSlot(Arc<OnceLock<ConnectorSupervisor>>);

impl ConnectorSlot {
    pub(crate) fn set(&self, supervisor: ConnectorSupervisor) {
        let _ = self.0.set(supervisor);
    }

    pub(crate) fn get(&self) -> Option<&ConnectorSupervisor> {
        self.0.get()
    }
}
