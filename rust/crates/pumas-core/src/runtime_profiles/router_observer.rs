//! A retained, generation-owned SSE observer. The process session cancels and
//! joins this task. It holds a weak owner except while checking or mutating an
//! exact session, so no permanent owner/task cycle is possible.
use super::{
    generate_llama_cpp_router_catalog, OwnedRuntimeProfileObservation, RuntimeProfileLaunchSpec,
    RuntimeProfileProcessOwner,
};
use crate::model_library::ModelLibrary;
use crate::models::*;
use crate::serving::ServingService;
use crate::{PumasError, Result};
use futures::{FutureExt, StreamExt};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::watch;

#[path = "router_catalog_sync.rs"]
mod catalog;
#[path = "router_snapshot.rs"]
mod snapshot;
const HTTP_BUDGET: Duration = Duration::from_secs(5);
const RECONNECT: Duration = Duration::from_secs(1);
/// Outcome of sampling the router's model list.
enum Sample {
    Published,
    /// The router did not answer the read; nothing was published.
    Unanswered(String),
}
/// Outcome of one sample while the observation is current.
enum Refresh {
    /// A full sample was published.
    Sampled,
    /// The router did not answer in time; a sample is still owed.
    Unanswered,
}

/// The earliest a lost router observation can be current again: the observer
/// waits this long before it reconnects (connecting and sampling then take
/// at most one HTTP budget each). Clients refused meanwhile may retry after it.
pub const ROUTER_OBSERVATION_RETRY_AFTER: Duration = RECONNECT;

/// Why a read of the router's model list did not produce a list.
enum ReadFailure {
    /// No answer arrived: a timeout or a transport failure. A busy router
    /// may do this; the observer's liveness rules decide what it means.
    Unanswered(String),
    /// The router answered with a refusal or a list that cannot be used.
    Answered(PumasError),
}

impl From<ReadFailure> for PumasError {
    fn from(failure: ReadFailure) -> Self {
        match failure {
            ReadFailure::Unanswered(reason) => error(&reason),
            ReadFailure::Answered(error) => error,
        }
    }
}

/// When the observer asks a quiet router whether it is still there.
///
/// llama-server's `/models/sse` sends nothing, not even a keepalive comment,
/// while no model changes state, so a silent stream is the normal state of a
/// loaded router, busy or idle, not a sign of loss. After `probe_after` of
/// silence the observer reads the router's model list; it declares the
/// observation lost only when nothing has been heard from the router for
/// `lost_after`. Each read is bounded by `read_budget`; the production values
/// leave room for at least two reads before the lease ends, so one slow or
/// busy answer never makes a loaded model unroutable. An owned process that
/// exited, or a listener it no longer owns, still ends the observation at
/// once, and so does an answer that is a refusal or cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RouterLiveness {
    pub probe_after: Duration,
    pub lost_after: Duration,
    pub read_budget: Duration,
}

impl Default for RouterLiveness {
    fn default() -> Self {
        Self {
            probe_after: Duration::from_secs(10),
            lost_after: Duration::from_secs(30),
            read_budget: HTTP_BUDGET,
        }
    }
}

/// A catalog reload the router did not answer: the preset was replaced and
/// `?reload=1` sent, but no answer arrived in time, as happens while the
/// router is busy. Whether it was applied is decided by a later read of the
/// router's model list (through the session's own listener): rows that match
/// the replacement confirm it; rows that still match the previous preset mean
/// it has not been applied yet, which is awaited for `lost_after` from the
/// reload. Until then the operation stays held, so no other model operation
/// starts, and the reload is never sent again.
struct UnconfirmedReload {
    operation: super::OwnedRouterModelOperation,
    previous: Vec<u8>,
    replacement: Vec<u8>,
    sent: tokio::time::Instant,
}

#[derive(Clone)]
pub(crate) struct RouterObserverContext {
    pub owner: Weak<RuntimeProfileProcessOwner>,
    pub library: Arc<ModelLibrary>,
    pub serving: Arc<ServingService>,
    pub liveness: RouterLiveness,
}
impl RouterObserverContext {
    pub(super) fn spawn_terminal(
        self,
        profile_id: RuntimeProfileId,
        generation: u64,
        mut terminal: watch::Receiver<Option<bool>>,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let Self { owner, serving, .. } = self;
        tokio::spawn(async move {
            let cleaned = terminal
                .wait_for(|value| value.is_some())
                .await
                .ok()
                .is_some_and(|value| *value == Some(true));
            if cleaned {
                if let Some(owner) = owner.upgrade() {
                    serving
                        .record_profile_unavailable_for_owned_generation(
                            &profile_id,
                            generation,
                            &owner,
                        )
                        .await?;
                }
            }
            Ok(())
        })
    }

    pub(super) fn spawn(
        self,
        spec: RuntimeProfileLaunchSpec,
        generation: u64,
        mut stop: watch::Receiver<bool>,
        mut terminal: watch::Receiver<Option<bool>>,
    ) -> tokio::task::JoinHandle<Result<()>> {
        tokio::spawn(async move {
            let mut worker = Observer::new(self, spec, generation);
            let mut panic = None;
            if !*stop.borrow() {
                tokio::select! {
                    biased;
                    _ = stop.wait_for(|stopped| *stopped) => {},
                outcome = std::panic::AssertUnwindSafe(worker.run()).catch_unwind() => {panic = outcome.err();},
                }
            }
            worker.unavailable("Owned router observation stopped");
            let cleaned = terminal
                .wait_for(|value| value.is_some())
                .await
                .ok()
                .is_some_and(|value| *value == Some(true));
            let terminal_result = if cleaned {
                if let Ok(owner) = worker.owner() {
                    worker
                        .context
                        .serving
                        .record_profile_unavailable_for_owned_generation(
                            &worker.spec.profile_id,
                            worker.generation,
                            &owner,
                        )
                        .await
                        .map(|_| ())
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            };
            if let Some(payload) = panic {
                std::panic::resume_unwind(payload);
            }
            terminal_result
        })
    }
}
struct Observer {
    context: RouterObserverContext,
    spec: RuntimeProfileLaunchSpec,
    generation: u64,
    receipt: Option<OwnedRuntimeProfileObservation>,
    sync: RouterProfileSyncStatus,
    client: reqwest::Client,
    catalog_dirty: bool,
    unconfirmed: Option<UnconfirmedReload>,
}
impl Observer {
    fn new(
        context: RouterObserverContext,
        spec: RuntimeProfileLaunchSpec,
        generation: u64,
    ) -> Self {
        let sync = RouterProfileSyncStatus {
            profile_id: spec.profile_id.clone(),
            generation,
            observation_state: RouterObservationState::Connecting,
            catalog_state: RouterCatalogState::Current,
            pending_model_ids: vec![],
            last_error: None,
        };
        let client = router_http_client(spec.endpoint_url.as_str());
        Self {
            context,
            spec,
            generation,
            receipt: None,
            sync,
            client,
            catalog_dirty: true,
            unconfirmed: None,
        }
    }
    fn owner(&self) -> Result<Arc<RuntimeProfileProcessOwner>> {
        self.context
            .owner
            .upgrade()
            .ok_or_else(|| error("Owned router API dropped"))
    }
    fn current(&mut self) -> Result<OwnedRuntimeProfileObservation> {
        let owner = self.owner()?;
        let receipt = owner
            .snapshot(&self.spec.profile_id)?
            .filter(|r| r.generation == self.generation)
            .ok_or_else(|| error("Owned router generation ended"))?;
        self.receipt = Some(receipt.clone());
        if !owner.owns_current_listener(&self.spec.profile_id, &receipt)? {
            return Err(error("Owned router listener unavailable"));
        }
        Ok(receipt)
    }
    fn unavailable(&mut self, message: &str) {
        self.sync.observation_state = RouterObservationState::Unavailable;
        self.sync.last_error = Some(message.into());
        if let (Some(receipt), Ok(owner)) = (&self.receipt, self.owner()) {
            let _ = self
                .context
                .serving
                .publish_router_sync(receipt, &owner, self.sync.clone());
        }
    }
    /// A reload still unconfirmed when its window has passed, while the
    /// router answers no model read (it may still be heard on its event
    /// stream), is not awaited longer: dropping its armed operation leaves
    /// the model state uncertain, and the observation ends with the reason.
    fn expire_unconfirmed_reload(&mut self) -> Result<()> {
        let lost_after = self.context.liveness.lost_after;
        if self
            .unconfirmed
            .as_ref()
            .is_none_or(|reload| reload.sent.elapsed() < lost_after)
        {
            return Ok(());
        }
        self.unconfirmed = None;
        self.sync.catalog_state = RouterCatalogState::Uncertain;
        Err(error(&format!(
            "Router did not apply its catalog reload within {}s",
            lost_after.as_secs()
        )))
    }
    /// After the observation ended: an unconfirmed reload whose window has
    /// passed, or whose session is gone, can no longer be confirmed. Dropping
    /// its armed operation leaves the router's model state uncertain, as an
    /// unanswered reload always did. Otherwise it is kept for the reconnect's
    /// first sample to settle.
    fn abandon_unconfirmed_reload_after_loss(&mut self) {
        let Some(reload) = &self.unconfirmed else {
            return;
        };
        if reload.sent.elapsed() >= self.context.liveness.lost_after || self.current().is_err() {
            self.unconfirmed = None;
            self.sync.catalog_state = RouterCatalogState::Uncertain;
        }
    }
    async fn run(&mut self) {
        let mut library_events = self.context.library.subscribe_model_library_update_events();
        let mut serving_events = self.context.serving.subscribe_updates();
        loop {
            let result = self
                .connected(&mut library_events, &mut serving_events)
                .await;
            self.abandon_unconfirmed_reload_after_loss();
            self.unavailable(
                &result
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "Router SSE disconnected".into()),
            );
            if self.context.owner.strong_count() == 0 {
                return;
            }
            tokio::time::sleep(RECONNECT).await;
        }
    }
    async fn connected(
        &mut self,
        library_events: &mut tokio::sync::broadcast::Receiver<ModelLibraryUpdateEvent>,
        serving_events: &mut tokio::sync::broadcast::Receiver<ServingStatusUpdateFeed>,
    ) -> Result<()> {
        self.current()?;
        // Establish subscription before the snapshot to avoid losing a transition
        // between the initial read and event registration.
        let response = tokio::time::timeout(
            HTTP_BUDGET,
            self.client
                .get(format!(
                    "{}/models/sse",
                    self.spec.endpoint_url.as_str().trim_end_matches('/')
                ))
                .send(),
        )
        .await
        .map_err(|_| error("Router SSE connection timed out"))?
        .map_err(http_error)?
        .error_for_status()
        .map_err(http_error)?;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"))
        {
            return Err(error("Router SSE content type invalid"));
        }
        let mut stream = response.bytes_stream();
        if let Sample::Unanswered(failure) = self.sample().await? {
            return Err(error(&failure));
        }
        let liveness = self.context.liveness;
        let mut buffer = Vec::new();
        // When the router last answered: stream bytes, a sample or a probe.
        let mut heard = tokio::time::Instant::now();
        // A sample the router has not yet answered.
        let mut sample_due = false;
        // After `probe_after` without stream bytes the router is sampled in
        // full, which both proves it alive and corrects any change it did not
        // announce. Without a change to read, an unanswered sample is retried
        // no sooner than `probe_after` later, and the last retry lands on the
        // lease end, which decides loss. A change announced meanwhile is read
        // at once.
        let mut next_probe = heard + liveness.probe_after;
        loop {
            let answered = tokio::select! {
                _event = library_events.recv() => {
                    self.catalog_dirty = true;
                    self.refresh(heard, liveness.lost_after).await?
                },
                event = serving_events.recv() => {
                    if event.is_err() {
                        self.catalog_dirty = true;
                    }
                    self.refresh(heard, liveness.lost_after).await?
                },
                _ = tokio::time::sleep_until(next_probe) => {
                    self.refresh(heard, liveness.lost_after).await?
                },
                chunk = stream.next() => {
                    let chunk=chunk.ok_or_else(||error("Router SSE disconnected"))?.map_err(http_error)?;
                    heard = tokio::time::Instant::now();
                    next_probe = heard + liveness.probe_after;
                    buffer.extend_from_slice(&chunk);
                    if buffer.len()>1024*1024 {return Err(error("Router SSE event exceeds size limit"));}
                    let mut changed=false;
                    while let Some(end)=buffer.windows(2).position(|bytes|bytes==b"\n\n") {
                        let frame=String::from_utf8(buffer.drain(..end+2).collect()).map_err(|_|error("Router SSE event is not UTF-8"))?;
                        for line in frame.lines().filter_map(|line|line.strip_prefix("data:")) {
                            let event:serde_json::Value=serde_json::from_str(line.trim()).map_err(|e|error(&e.to_string()))?;
                            if event.get("model").and_then(|v|v.as_str()).is_none() || event.get("event").and_then(|v|v.as_str()).is_none() {return Err(error("Malformed router SSE event"));}
                            changed=true;
                        }
                    }
                    // A reload awaiting confirmation is read for at every
                    // chunk, so stream chatter cannot defer its deadline.
                    if !changed && !sample_due && self.unconfirmed.is_none() {
                        continue;
                    }
                    self.refresh(heard, liveness.lost_after).await?
                }
            };
            let now = tokio::time::Instant::now();
            match answered {
                Refresh::Sampled => {
                    sample_due = false;
                    heard = now;
                }
                Refresh::Unanswered => sample_due = true,
            }
            next_probe = (now + liveness.probe_after)
                .min(heard + liveness.lost_after)
                .max(now);
            if let Some(reload) = &self.unconfirmed {
                next_probe = next_probe.min((reload.sent + liveness.lost_after).max(now));
            }
        }
    }
    /// Sample the router's models and publish them (an unchanged sample
    /// publishes no event).
    ///
    /// A busy router may answer late or not at all. That keeps the
    /// observation while the owned process and its listener are current and
    /// the router was heard within `lost_after`; the read is retried later.
    /// An error ends the observation: the session is gone, the router has not
    /// been heard for `lost_after`, or its answer cannot be trusted.
    async fn refresh(
        &mut self,
        heard: tokio::time::Instant,
        lost_after: Duration,
    ) -> Result<Refresh> {
        let failure = match self.sample().await? {
            Sample::Published => return Ok(Refresh::Sampled),
            Sample::Unanswered(failure) => failure,
        };
        self.expire_unconfirmed_reload()?;
        if heard.elapsed() >= lost_after {
            return Err(error(&format!(
                "Router has not answered for {}s: {failure}",
                lost_after.as_secs()
            )));
        }
        tracing::debug!(
            profile = self.spec.profile_id.as_str(),
            %failure,
            "busy llama.cpp router did not answer a model read; keeping its observation"
        );
        self.current()?;
        Ok(Refresh::Unanswered)
    }
    async fn sample(&mut self) -> Result<Sample> {
        // A concurrent serving receipt settlement invalidates the complete sample.
        // Re-read rather than replaying a late external observation over it.
        for _ in 0..8 {
            let receipt = self.current()?;
            // The owner is not kept alive during the read.
            let unknown = self
                .context
                .serving
                .unknown_router_loads(&self.spec.profile_id, Some((&*self.owner()?, &receipt)))?;
            let cursor = self.context.serving.status().await.snapshot.cursor;
            let response = match self.read_model_list(false).await {
                Ok(response) => response,
                Err(ReadFailure::Unanswered(failure)) => return Ok(Sample::Unanswered(failure)),
                Err(ReadFailure::Answered(error)) => return Err(error),
            };
            let owner = self.owner()?;
            // The answer may tell what became of them.
            let told = |model: &str| snapshot::load_is_over(&response, model);
            let profile_id = &self.spec.profile_id;
            let settled = unknown.settle_owned_router(&owner, profile_id, &receipt, told)?;
            let (preset, busy, uncertain) =
                owner.router_observation_preset(profile_id, &receipt)?;
            if uncertain {
                // The loads stay unknown as well. A model that it has loaded would
                // otherwise be taken for one that can be started elsewhere.
                self.sync.catalog_state = RouterCatalogState::Uncertain;
                return Err(error("Router model state is uncertain; restart required"));
            }
            self.context
                .serving
                .settle_unknown_loads(profile_id, &unknown, told, settled);
            let rows = match self.unconfirmed.take() {
                Some(reload) => self.settle_reload(reload, response, &receipt)?,
                None => snapshot::decode(response, &preset, &self.spec, &receipt)?,
            };
            if self.catalog_dirty && !busy && self.reconcile_catalog(&receipt).await? {
                continue;
            }
            self.sync.observation_state = RouterObservationState::Current;
            self.sync.catalog_state = if self.sync.pending_model_ids.is_empty()
                && !self.catalog_dirty
                && self.unconfirmed.is_none()
            {
                RouterCatalogState::Current
            } else {
                RouterCatalogState::Pending
            };
            self.sync.last_error = None;
            if self.context.serving.publish_router_observation(
                &self.spec.profile_id,
                &receipt,
                &owner,
                &cursor,
                rows,
                self.sync.clone(),
            )? {
                return Ok(Sample::Published);
            }
        }
        Err(error(
            "Serving operations changed during router observation",
        ))
    }
    async fn reconcile_catalog(
        &mut self,
        receipt: &OwnedRuntimeProfileObservation,
    ) -> Result<bool> {
        let desired = generate_llama_cpp_router_catalog(self.context.library.clone()).await?;
        let owner = self.owner()?;
        let (preset, busy, uncertain) =
            owner.router_observation_preset(&self.spec.profile_id, receipt)?;
        if busy {
            return Ok(false);
        }
        if uncertain {
            self.sync.catalog_state = RouterCatalogState::Uncertain;
            return Err(error("Router model state is uncertain"));
        }
        let (replacement, pending) =
            catalog::merge_additions(&preset, desired.preset_ini.as_bytes())?;
        self.sync.pending_model_ids = pending;
        if replacement == preset {
            self.catalog_dirty = false;
            return Ok(false);
        }
        let mut operation = match owner.begin_router_model_operation(&self.spec.profile_id, receipt)
        {
            Ok(operation) => operation,
            Err(err) => {
                let (_, busy, _) =
                    owner.router_observation_preset(&self.spec.profile_id, receipt)?;
                if busy {
                    return Ok(false);
                }
                return Err(err);
            }
        };
        // Recompute against the exact version protected by this operation.
        let preset = operation.preset()?;
        let (replacement, pending) =
            catalog::merge_additions(&preset, desired.preset_ini.as_bytes())?;
        self.sync.pending_model_ids = pending;
        if replacement == preset {
            operation.finish()?;
            self.catalog_dirty = false;
            return Ok(false);
        }
        let sent = tokio::time::Instant::now();
        // `Ok(Some(_))`: the router did not answer the reload.
        let result: Result<Option<String>> = async {
            operation
                .replace_preset(preset.clone(), replacement.clone())
                .await?;
            operation.mark_mutating()?;
            match self.read_model_list(true).await {
                Ok(value) => {
                    snapshot::decode(value, &replacement, &self.spec, receipt)?;
                    Ok(None)
                }
                Err(ReadFailure::Unanswered(failure)) => Ok(Some(failure)),
                Err(ReadFailure::Answered(error)) => Err(error),
            }
        }
        .await;
        self.catalog_dirty = false;
        match result {
            Ok(None) => {
                operation.finish()?;
                Ok(true)
            }
            Ok(Some(failure)) => {
                tracing::debug!(
                    profile = self.spec.profile_id.as_str(),
                    %failure,
                    "busy llama.cpp router did not answer its catalog reload; awaiting confirmation"
                );
                self.unconfirmed = Some(UnconfirmedReload {
                    operation,
                    previous: preset,
                    replacement,
                    sent,
                });
                Ok(false)
            }
            Err(err) => {
                self.sync.catalog_state = RouterCatalogState::Uncertain;
                Err(err)
            }
        }
    }
    /// Settle an unconfirmed reload from a read of the router's model list
    /// and return the rows it describes (see [`UnconfirmedReload`]).
    fn settle_reload(
        &mut self,
        reload: UnconfirmedReload,
        response: serde_json::Value,
        receipt: &OwnedRuntimeProfileObservation,
    ) -> Result<Vec<ServedModelStatus>> {
        if let Ok(rows) =
            snapshot::decode(response.clone(), &reload.replacement, &self.spec, receipt)
        {
            reload.operation.finish()?;
            return Ok(rows);
        }
        let lost_after = self.context.liveness.lost_after;
        match snapshot::decode(response, &reload.previous, &self.spec, receipt) {
            Ok(rows) if reload.sent.elapsed() < lost_after => {
                self.unconfirmed = Some(reload);
                Ok(rows)
            }
            outcome => {
                // Dropping the armed operation records the uncertainty.
                drop(reload);
                self.sync.catalog_state = RouterCatalogState::Uncertain;
                Err(outcome.err().unwrap_or_else(|| {
                    error(&format!(
                        "Router did not apply its catalog reload within {}s",
                        lost_after.as_secs()
                    ))
                }))
            }
        }
    }
    async fn read_model_list(
        &self,
        reload: bool,
    ) -> std::result::Result<serde_json::Value, ReadFailure> {
        let url = format!(
            "{}/v1/models{}",
            self.spec.endpoint_url.as_str().trim_end_matches('/'),
            if reload { "?reload=1" } else { "" }
        );
        let unanswered = |error: reqwest::Error| ReadFailure::Unanswered(error.to_string());
        let answered = |message: &str| ReadFailure::Answered(error(message));
        tokio::time::timeout(self.context.liveness.read_budget, async {
            // A refused connection is an answer: nothing listens there.
            let response = self.client.get(url).send().await.map_err(|e| {
                if e.is_connect() && !e.is_timeout() {
                    ReadFailure::Answered(http_error(e))
                } else {
                    unanswered(e)
                }
            })?;
            let response = response
                .error_for_status()
                .map_err(|e| ReadFailure::Answered(http_error(e)))?;
            if response
                .content_length()
                .is_some_and(|n| n > 8 * 1024 * 1024)
            {
                return Err(answered("Router snapshot too large"));
            }
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(unanswered)?;
                if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
                    return Err(answered("Router snapshot too large"));
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|e| answered(&e.to_string()))
        })
        .await
        .map_err(|_| ReadFailure::Unanswered("Router model read timed out".into()))?
    }
}
/// Router observation never follows redirects and, for a loopback router,
/// never goes through `HTTP_PROXY`/`ALL_PROXY` or system proxy settings.
fn router_http_client(endpoint: &str) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(HTTP_BUDGET)
        .redirect(reqwest::redirect::Policy::none());
    let builder = if is_loopback_endpoint(endpoint) {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().expect("router HTTP client")
}
fn is_loopback_endpoint(endpoint: &str) -> bool {
    match url::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host().map(|host| host.to_owned()))
    {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}
fn error(message: &str) -> PumasError {
    PumasError::Other(message.into())
}
fn http_error(error: reqwest::Error) -> PumasError {
    PumasError::Other(error.to_string())
}
#[cfg(test)]
mod loopback_tests {
    #[test]
    fn loopback_router_endpoints_bypass_proxies() {
        for endpoint in [
            "http://127.0.0.1:8080",
            "http://[::1]:1/",
            "http://localhost:9/",
        ] {
            assert!(super::is_loopback_endpoint(endpoint), "{endpoint}");
        }
        for endpoint in [
            "http://10.1.2.3:8080",
            "https://router.example/",
            "not a url",
        ] {
            assert!(!super::is_loopback_endpoint(endpoint), "{endpoint}");
        }
    }
}
