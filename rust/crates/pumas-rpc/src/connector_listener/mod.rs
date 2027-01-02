//! The connector listener (ADR 0017 section 4).
//!
//! Shared calls from a connector plugin (a community-compute network's agent
//! on this machine) never reach `/v1`. Each running connector instance gets
//! a listener of its own on `127.0.0.1` at a random port, opened before the
//! connector starts and shut down after it stops. Every request must carry
//! the per-launch key as `Authorization: Bearer <key>`. The listener serves
//! only `GET /v1/models` (the shared models served now), the allowed
//! endpoints, `GET /openapi.json` and `OPTIONS` on those routes; every other
//! path is 404 with the list of routes served.
//!
//! A shared call enters the same handlers and pipeline as `/v1` through a
//! [`ConnectorServingPath`], tagged with the connector's origin. It is in a
//! lower admission class than the owner's calls: it holds none of the `/v1`
//! gateway's admission, and it is admitted only while no owner generation is
//! in flight ([`OwnerActivity`]). Shared calls in flight finish when they can
//! run beside the owner's next generation and are cancelled through the
//! generation lifetime's disconnect path when they cannot. Results are
//! returned inline only, and responses name the model by its shared alias.

// The connector supervisor (ADR 0017 phase C1) opens listeners; until it
// lands, only the tests do.
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod cloud;
mod owner_activity;
mod routes;
mod serving_path;
mod usage;

#[cfg(test)]
mod tests;

pub(crate) use cloud::{CloudOffer, CloudSharing};
pub(crate) use owner_activity::{track_owner_generation, OwnerActivity};
pub(crate) use serving_path::{ConnectorServingPath, GatewayServingPath};
pub(crate) use usage::{ListenerUsage, BUSY_CODE, LISTENER_REFUSALS};

use crate::contract::model_operations::Capability;
use crate::server::ShutdownRequest;
use pumas_library::secret_store::Secret;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// An endpoint a connector may relay, from the closed set of ADR 0017
/// section 1 that has a gateway route. `videos` has none and is never
/// offered (owner decision 2026-12-16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorEndpoint {
    Chat,
    Images,
    Speech,
    Transcriptions,
}

impl ConnectorEndpoint {
    pub(crate) const ALL: [Self; 4] =
        [Self::Chat, Self::Images, Self::Speech, Self::Transcriptions];

    /// The endpoint's name in manifests, capabilities and status.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Images => "images",
            Self::Speech => "speech",
            Self::Transcriptions => "transcriptions",
        }
    }

    /// The gateway route it maps to.
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Chat => "/v1/chat/completions",
            Self::Images => "/v1/images/generations",
            Self::Speech => "/v1/audio/speech",
            Self::Transcriptions => "/v1/audio/transcriptions",
        }
    }

    /// The capability it runs, whose names a grant can give it by.
    pub(crate) const fn capability(self) -> Capability {
        match self {
            Self::Chat => Capability::ChatGeneration,
            Self::Images => Capability::ImageGeneration,
            Self::Speech => Capability::SpeechGeneration,
            Self::Transcriptions => Capability::AudioTranscription,
        }
    }

    pub(crate) fn for_path(path: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|endpoint| endpoint.path() == path)
    }

    /// The endpoint a manifest or the owner names, or why it is refused.
    pub(crate) fn parse(name: &str) -> Result<Self, ConnectorListenerError> {
        if name == "videos" {
            return Err(ConnectorListenerError::new(
                "videos is never shared: Pumas has no /v1/videos route, and video results are stored artifacts, which a shared call may not leave behind",
            ));
        }
        Self::ALL
            .into_iter()
            .find(|endpoint| endpoint.name() == name)
            .ok_or_else(|| {
                ConnectorListenerError::new(format!(
                    "\"{name}\" is not a shareable endpoint; use chat, images, speech or transcriptions"
                ))
            })
    }
}

/// A model the owner shares: the name strangers see and the `/v1` model id
/// a profile serves it under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedModel {
    /// The name the network sees; responses name the model by it.
    pub(crate) alias: String,
    /// The id `/v1/models` lists for the model (its gateway alias or library
    /// id). It never leaves this machine.
    pub(crate) served_id: String,
    /// Its library id, for the usage ledger.
    pub(crate) model_id: String,
    /// The endpoints it is shared for.
    pub(crate) endpoints: BTreeSet<ConnectorEndpoint>,
    /// A cloud provider runs it. Then `served_id` and `model_id` are both its
    /// cloud model id, and whether it is offered is asked with each use.
    pub(crate) is_cloud: bool,
}

/// What one listener serves. The key is generated per launch
/// ([`pumas_library::secret_store::generate_ephemeral_key`]) and never stored.
#[derive(Clone, Debug)]
pub(crate) struct ConnectorListenerConfig {
    /// The connector instance, for status and logs.
    pub(crate) connector_id: String,
    /// The per-launch key every request must present as a bearer token.
    pub(crate) key: Secret,
    /// Picked models a profile serves now.
    pub(crate) shared_models: Vec<SharedModel>,
    /// The aliases of picked models no profile serves now, with the library
    /// id of each for the usage ledger. A call naming one
    /// is refused 503 `model_unavailable` (shared here, back once it is
    /// served again), not 404 `model_not_shared`, which is for a name the
    /// owner never picked. `/v1/models` does not list them.
    pub(crate) unserved_aliases: BTreeMap<String, String>,
    /// The allowed endpoints; never empty.
    pub(crate) endpoints: BTreeSet<ConnectorEndpoint>,
    /// Whether requests may carry tool-calling fields.
    pub(crate) allow_tools: bool,
    /// Calls to cloud models that run at once, whichever models they are.
    pub(crate) cloud_calls: usize,
}

impl ConnectorListenerConfig {
    fn validate(&self) -> Result<(), ConnectorListenerError> {
        if self.connector_id.trim().is_empty() {
            return Err(ConnectorListenerError::new(
                "a connector listener needs its connector's id",
            ));
        }
        // 128 bits at least: the key is the only thing that tells shared
        // traffic from any other local program.
        if self.key.expose().len() < 32 {
            return Err(ConnectorListenerError::new(
                "the listener key is too short; generate one per launch with generate_ephemeral_key",
            ));
        }
        if self.endpoints.is_empty() {
            return Err(ConnectorListenerError::new(
                "no endpoint is allowed, so there is nothing to share; allow at least one endpoint",
            ));
        }
        let mut aliases = BTreeSet::new();
        for model in &self.shared_models {
            if model.alias.trim().is_empty() || model.served_id.trim().is_empty() {
                return Err(ConnectorListenerError::new(
                    "every shared model needs a non-empty alias and served model id",
                ));
            }
            if !aliases.insert(model.alias.as_str()) {
                return Err(ConnectorListenerError::new(format!(
                    "the shared alias \"{}\" names more than one model",
                    model.alias
                )));
            }
        }
        for alias in self.unserved_aliases.keys() {
            if alias.trim().is_empty() {
                return Err(ConnectorListenerError::new(
                    "every picked model needs a non-empty alias",
                ));
            }
            if aliases.contains(alias.as_str()) {
                return Err(ConnectorListenerError::new(format!(
                    "the shared alias \"{alias}\" is both served and not served"
                )));
            }
        }
        Ok(())
    }
}

/// Why a listener could not be opened or updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectorListenerError {
    reason: String,
}

impl ConnectorListenerError {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    pub(crate) fn reason(&self) -> &str {
        &self.reason
    }
}

impl std::fmt::Display for ConnectorListenerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for ConnectorListenerError {}

/// What a listener needs from the server: the serving path shared calls
/// enter and the owner's activity they yield to.
#[derive(Clone)]
pub(crate) struct ConnectorListenerDeps {
    pub(crate) serving: Arc<dyn ConnectorServingPath>,
    pub(crate) owner_activity: OwnerActivity,
    pub(crate) cloud: Arc<dyn CloudSharing>,
}

impl ConnectorListenerDeps {
    /// The server's own serving path and owner activity.
    pub(crate) fn from_app_state(state: &Arc<crate::server::AppState>) -> Self {
        Self {
            serving: Arc::new(GatewayServingPath::new(state.clone())),
            owner_activity: state.owner_activity.clone(),
            cloud: Arc::new(crate::handlers::cloud_sharing::AppCloudSharing::new(state)),
        }
    }
}

/// Why sharing is paused. Local status only: shared callers are told
/// `box_busy` and nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PauseReason {
    OwnerActive,
}

/// The listener's admission state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ListenerState {
    Open,
    Paused {
        reason: PauseReason,
    },
    /// Admission closed (draining or stopped): new shared calls are refused.
    Closed,
}

/// A listener's status for the connector's local status projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ConnectorListenerStatus {
    pub(crate) connector_id: String,
    #[serde(flatten)]
    pub(crate) state: ListenerState,
    /// Shared calls admitted and not yet finished.
    pub(crate) in_flight: usize,
}

/// State shared by the listener's request tasks and its handle.
pub(super) struct Shared {
    pub(super) config: RwLock<Arc<ConnectorListenerConfig>>,
    pub(super) admission_open: watch::Sender<bool>,
    /// The owner turned sharing off: calls to cloud models end now.
    pub(super) cloud_ended: watch::Sender<bool>,
    pub(super) deps: ConnectorListenerDeps,
    pub(super) in_flight: watch::Sender<usize>,
    /// Shared calls in flight per served model.
    pub(super) per_model: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    pub(super) usage: ListenerUsage,
    /// How many calls have ended, each already in the ledger.
    pub(super) recorded: watch::Sender<u64>,
}

impl Shared {
    pub(super) fn config(&self) -> Arc<ConnectorListenerConfig> {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn model_in_flight(&self, served_id: &str) -> usize {
        self.per_model
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(served_id)
            .copied()
            .unwrap_or(0)
    }

    /// Resolves when nothing more is admitted.
    pub(super) async fn admission_closed(&self) {
        // The sender is in `self`, so the wait cannot fail.
        let mut open = self.admission_open.subscribe();
        let _ = open.wait_for(|open| !*open).await;
    }

    fn state(&self) -> ListenerState {
        if !*self.admission_open.borrow() {
            ListenerState::Closed
        } else if self.deps.owner_activity.is_active() {
            ListenerState::Paused {
                reason: PauseReason::OwnerActive,
            }
        } else {
            ListenerState::Open
        }
    }
}

/// A connector listener: open on demand, shut down after its connector stops.
pub(crate) struct ConnectorListener;

impl ConnectorListener {
    /// Bind `127.0.0.1` at a random port and serve `config`.
    pub(crate) async fn open(
        config: ConnectorListenerConfig,
        deps: ConnectorListenerDeps,
        usage: ListenerUsage,
    ) -> Result<ConnectorListenerHandle, ConnectorListenerError> {
        config.validate()?;
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(|error| {
                ConnectorListenerError::new(format!(
                    "the connector listener could not bind a loopback port: {error}"
                ))
            })?;
        let addr = listener.local_addr().map_err(|error| {
            ConnectorListenerError::new(format!(
                "the connector listener's port could not be read: {error}"
            ))
        })?;
        let shared = Arc::new(Shared {
            config: RwLock::new(Arc::new(config)),
            admission_open: watch::Sender::new(true),
            cloud_ended: watch::Sender::new(false),
            deps,
            in_flight: watch::Sender::new(0),
            per_model: Default::default(),
            usage,
            recorded: watch::Sender::new(0),
        });
        let shutdown = ShutdownRequest::default();
        let task = tokio::spawn(crate::http_transport::serve(
            listener,
            routes::router(shared.clone()),
            shutdown.clone(),
            crate::http_transport::HttpShutdownPolicy::default(),
        ));
        Ok(ConnectorListenerHandle {
            addr,
            shared,
            shutdown,
            task: tokio::sync::Mutex::new(Some(task)),
        })
    }
}

/// The supervisor's handle on one open listener.
pub(crate) struct ConnectorListenerHandle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    shutdown: ShutdownRequest,
    task: tokio::sync::Mutex<Option<JoinHandle<anyhow::Result<()>>>>,
}

impl ConnectorListenerHandle {
    /// `http://127.0.0.1:<port>`: the connector's `{engine_url}`.
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Replace what the listener serves; requests admitted from now on see it.
    pub(crate) fn update(
        &self,
        config: ConnectorListenerConfig,
    ) -> Result<(), ConnectorListenerError> {
        config.validate()?;
        *self
            .shared
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(config);
        Ok(())
    }

    /// Refuse new shared calls from now on; calls that a model has continue.
    pub(crate) fn close_admission(&self) {
        self.shared.admission_open.send_replace(false);
    }

    /// End the calls to cloud models that run, each of which costs the owner
    /// more the longer it goes on.
    pub(crate) fn end_cloud_calls(&self) {
        self.shared.cloud_ended.send_replace(true);
    }

    /// Shared calls admitted and not yet finished.
    pub(crate) fn in_flight(&self) -> usize {
        *self.shared.in_flight.borrow()
    }

    /// Watch the count of shared calls in flight (each call entering or
    /// leaving changes it), so a status can follow it without polling.
    pub(crate) fn watch_in_flight(&self) -> watch::Receiver<usize> {
        self.shared.in_flight.subscribe()
    }

    /// Watch the shared calls recorded in the usage ledger: each finished or
    /// refused call changes it.
    pub(crate) fn watch_usage(&self) -> watch::Receiver<u64> {
        self.shared.recorded.subscribe()
    }

    /// Resolves once no shared call is in flight. Callers bound the wait.
    pub(crate) async fn drained(&self) {
        let mut in_flight = self.shared.in_flight.subscribe();
        // The sender lives as long as `self`, so `wait_for` cannot fail here.
        let _ = in_flight.wait_for(|count| *count == 0).await;
    }

    pub(crate) fn status(&self) -> ConnectorListenerStatus {
        let config = self.shared.config();
        ConnectorListenerStatus {
            connector_id: config.connector_id.clone(),
            state: self.shared.state(),
            in_flight: self.in_flight(),
        }
    }

    /// Close admission and the port. Calls in flight get the transport's
    /// shutdown grace; call [`Self::drained`] first to let them finish.
    pub(crate) async fn shutdown(&self) -> anyhow::Result<()> {
        self.close_admission();
        self.shutdown.request();
        let task = self.task.lock().await.take();
        match task {
            Some(task) => task.await?,
            None => Ok(()),
        }
    }
}

impl Drop for ConnectorListenerHandle {
    fn drop(&mut self) {
        self.close_admission();
        self.shutdown.request();
    }
}
