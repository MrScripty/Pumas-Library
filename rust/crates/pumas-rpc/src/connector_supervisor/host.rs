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

/// A model in the library and the shareable endpoints its own declarations
/// (task and modalities) name. Empty when it declares none Pumas can map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LibraryModelFact {
    pub(crate) model_id: String,
    pub(crate) endpoints: BTreeSet<ConnectorEndpoint>,
}

/// The endpoints a model record declares, from its primary task or, without
/// one, its input and output modalities.
pub(crate) fn declared_endpoints(metadata: &serde_json::Value) -> BTreeSet<ConnectorEndpoint> {
    let task = metadata["task_type_primary"].as_str().unwrap_or_default();
    let by_task = match task {
        "text-generation" | "image-text-to-text" | "conversational" | "text2text-generation" => {
            Some(ConnectorEndpoint::Chat)
        }
        "text-to-image" | "image-to-image" => Some(ConnectorEndpoint::Images),
        "text-to-speech" | "text-to-audio" => Some(ConnectorEndpoint::Speech),
        "automatic-speech-recognition" | "audio-to-text" => Some(ConnectorEndpoint::Transcriptions),
        _ => None,
    };
    if let Some(endpoint) = by_task {
        return [endpoint].into();
    }
    let list = |key: &str| -> Vec<String> {
        metadata[key]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (inputs, outputs) = (list("input_modalities"), list("output_modalities"));
    let has = |set: &[String], name: &str| set.iter().any(|value| value == name);
    let mut endpoints = BTreeSet::new();
    if has(&inputs, "text") && has(&outputs, "text") {
        endpoints.insert(ConnectorEndpoint::Chat);
    }
    if has(&outputs, "image") {
        endpoints.insert(ConnectorEndpoint::Images);
    }
    if has(&inputs, "text") && has(&outputs, "audio") {
        endpoints.insert(ConnectorEndpoint::Speech);
    }
    if has(&inputs, "audio") && has(&outputs, "text") {
        endpoints.insert(ConnectorEndpoint::Transcriptions);
    }
    endpoints
}

pub(crate) trait ConnectorHost: Send + Sync + 'static {
    /// Every model in the library.
    fn library_models(&self) -> BoxFuture<'static, Result<Vec<LibraryModelFact>, String>>;
    fn listener_deps(&self) -> Result<ConnectorListenerDeps, String>;
    fn owner_activity(&self) -> OwnerActivity;
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<ServedModelFact>, String>>;
    /// Fires whenever what profiles serve may have changed.
    fn served_changes(&self) -> broadcast::Receiver<()>;
    /// Fires whenever the library's models may have changed.
    fn library_changes(&self) -> broadcast::Receiver<()>;
}

/// The production host: the server's own state.
pub(crate) struct AppConnectorHost {
    state: Weak<AppState>,
    owner_activity: OwnerActivity,
    changes: broadcast::Sender<()>,
    library: broadcast::Sender<()>,
    _forward: tokio::task::JoinHandle<()>,
    _library_forward: tokio::task::JoinHandle<()>,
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
        let (library, _) = broadcast::channel(16);
        let library_sender = library.clone();
        let weak = Arc::downgrade(state);
        // Ends when the library's update stream does, or fails; the reason
        // is logged, and the list then refreshes only with serving changes.
        let library_forward = tokio::spawn(async move {
            let subscriber = async {
                let state = weak
                    .upgrade()
                    .ok_or("Pumas is shutting down")
                    .map_err(str::to_owned)?;
                let cursor = state
                    .api
                    .list_model_library_updates_since(None, 1)
                    .await
                    .map_err(|error| error.to_string())?
                    .cursor;
                state
                    .api
                    .subscribe_model_library_update_stream_since(&cursor)
                    .await
                    .map_err(|error| error.to_string())
            };
            let mut subscriber = match subscriber.await {
                Ok(subscriber) => subscriber,
                Err(reason) => {
                    tracing::warn!("connector library watch did not start: {reason}");
                    return;
                }
            };
            loop {
                match subscriber.next_event().await {
                    Ok(_) => {
                        let _ = library_sender.send(());
                    }
                    Err(error) => {
                        tracing::warn!("connector library watch ended: {error}");
                        return;
                    }
                }
            }
        });
        Self {
            state: Arc::downgrade(state),
            owner_activity: state.owner_activity.clone(),
            changes,
            library,
            _forward: forward,
            _library_forward: library_forward,
        }
    }
}

impl Drop for AppConnectorHost {
    fn drop(&mut self) {
        self._forward.abort();
        self._library_forward.abort();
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
                    endpoints: declared_endpoints(&record.metadata),
                    model_id: record.id,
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

    fn library_changes(&self) -> broadcast::Receiver<()> {
        self.library.subscribe()
    }
}
