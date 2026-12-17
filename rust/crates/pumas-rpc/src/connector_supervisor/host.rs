//! What the supervisor reads from the server: the listener's dependencies,
//! the models profiles serve now, and when that set changes.

use crate::connector_listener::{ConnectorEndpoint, ConnectorListenerDeps, OwnerActivity};
use crate::server::AppState;
use futures::future::BoxFuture;
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use tokio::sync::broadcast;

/// A model a profile serves now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServedModelFact {
    /// The library model id (what the owner picks).
    pub(crate) model_id: String,
    /// The id `/v1/models` lists it under.
    pub(crate) served_id: String,
    /// The shareable endpoints its capabilities give.
    pub(crate) endpoints: BTreeSet<ConnectorEndpoint>,
    /// Requests it serves at once, when known.
    pub(crate) slots: Option<u32>,
}

/// A model in the library: its id and type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LibraryModelFact {
    pub(crate) model_id: String,
    pub(crate) model_type: String,
}

/// The shareable endpoints a library model's type can offer when it is
/// served. What a served model offers comes from its live capabilities.
pub(crate) fn endpoints_for_model_type(model_type: &str) -> BTreeSet<ConnectorEndpoint> {
    match model_type {
        "llm" | "vlm" => [ConnectorEndpoint::Chat].into(),
        "diffusion" => [ConnectorEndpoint::Images].into(),
        "audio" => [ConnectorEndpoint::Speech, ConnectorEndpoint::Transcriptions].into(),
        _ => BTreeSet::new(),
    }
}

pub(crate) trait ConnectorHost: Send + Sync + 'static {
    /// Every model in the library.
    fn library_models(&self) -> BoxFuture<'static, Result<Vec<LibraryModelFact>, String>>;
    fn listener_deps(&self) -> Result<ConnectorListenerDeps, String>;
    fn owner_activity(&self) -> OwnerActivity;
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<ServedModelFact>, String>>;
    /// Fires whenever what profiles serve may have changed.
    fn served_changes(&self) -> broadcast::Receiver<()>;
}

/// The production host: the server's own state.
pub(crate) struct AppConnectorHost {
    state: Weak<AppState>,
    owner_activity: OwnerActivity,
    changes: broadcast::Sender<()>,
    _forward: tokio::task::JoinHandle<()>,
}

impl AppConnectorHost {
    pub(crate) fn new(state: &Arc<AppState>) -> Self {
        let (changes, _) = broadcast::channel(16);
        let mut updates = state.api.subscribe_serving_status_updates();
        let sender = changes.clone();
        // Ends with the serving service's sender, at shutdown.
        let forward = tokio::spawn(async move {
            while !matches!(
                updates.recv().await,
                Err(broadcast::error::RecvError::Closed)
            ) {
                let _ = sender.send(());
            }
        });
        Self {
            state: Arc::downgrade(state),
            owner_activity: state.owner_activity.clone(),
            changes,
            _forward: forward,
        }
    }
}

impl Drop for AppConnectorHost {
    fn drop(&mut self) {
        self._forward.abort();
    }
}

/// The shareable endpoint a `/v1/models` capability names, if any.
pub(crate) fn endpoint_for_capability(capability: &str) -> Option<ConnectorEndpoint> {
    match capability {
        "chat" => Some(ConnectorEndpoint::Chat),
        "images" | "image_generation" => Some(ConnectorEndpoint::Images),
        "speech" | "speech_generation" => Some(ConnectorEndpoint::Speech),
        "transcriptions" | "audio_transcription" => Some(ConnectorEndpoint::Transcriptions),
        _ => None,
    }
}

impl ConnectorHost for AppConnectorHost {
    fn library_models(&self) -> BoxFuture<'static, Result<Vec<LibraryModelFact>, String>> {
        let state = self.state.upgrade();
        Box::pin(async move {
            let state = state.ok_or_else(|| "Pumas is shutting down".to_string())?;
            let records = state
                .api
                .list_models()
                .await
                .map_err(|error| format!("the model library could not be read: {error}"))?;
            Ok(records
                .into_iter()
                .map(|record| LibraryModelFact {
                    model_id: record.id,
                    model_type: record.model_type,
                })
                .collect())
        })
    }

    fn listener_deps(&self) -> Result<ConnectorListenerDeps, String> {
        self.state
            .upgrade()
            .map(|state| ConnectorListenerDeps::from_app_state(&state))
            .ok_or_else(|| "Pumas is shutting down".to_string())
    }

    fn owner_activity(&self) -> OwnerActivity {
        self.owner_activity.clone()
    }

    fn served_models(&self) -> BoxFuture<'static, Result<Vec<ServedModelFact>, String>> {
        let state = self.state.upgrade();
        Box::pin(async move {
            let state = state.ok_or_else(|| "Pumas is shutting down".to_string())?;
            let status = state
                .api
                .get_serving_status()
                .await
                .map_err(|error| format!("the serving status cannot be read: {error}"))?;
            let loaded: Vec<_> = status
                .snapshot
                .served_models
                .into_iter()
                .filter(|model| {
                    model.load_state == pumas_library::models::ServedModelLoadState::Loaded
                })
                .collect();
            let capacity = state
                .api
                .served_request_capacity(&loaded)
                .await
                .unwrap_or_default();
            let listed = crate::connector_listener::GatewayServingPath::new(state.clone());
            let entries = crate::connector_listener::ConnectorServingPath::served_models(&listed)
                .await
                .unwrap_or_default();
            Ok(loaded
                .into_iter()
                .map(|model| {
                    let served_id = model.model_alias.clone().unwrap_or(model.model_id.clone());
                    let endpoints = entries
                        .iter()
                        .find(|entry| entry["id"].as_str() == Some(served_id.as_str()))
                        .and_then(|entry| entry["capabilities"].as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|capability| capability.as_str())
                        .filter_map(endpoint_for_capability)
                        .collect();
                    let slots = capacity
                        .iter()
                        .filter(|capacity| {
                            capacity.model_id == model.model_id
                                && capacity.profile_id == model.profile_id
                        })
                        .find_map(|capacity| capacity.slots);
                    ServedModelFact {
                        model_id: model.model_id,
                        served_id,
                        endpoints,
                        slots,
                    }
                })
                .collect())
        })
    }

    fn served_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}
