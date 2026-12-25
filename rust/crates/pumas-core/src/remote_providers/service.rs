//! The remote providers a build ships, their settings, states and catalogs
//! (ADR 0018 sections 3 to 5).
//!
//! Nothing contacts a provider until its owner turns it on, which needs the
//! notice accepted. After that its model list and prices are read when it is
//! turned on, at its refresh interval, and when the owner asks. A read that
//! fails keeps the last list and prices with their age.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Notify};
use url::Url;

use super::catalog::{read_entry, read_prices, PriceReading, RemoteModel, LIFECYCLE_RETIRED};
use super::gemini;
use super::price_list::{self, PriceListReading, PricedRow};
use super::pricing::{Amount, HeadlinePrice, ModelPricing, Price, PriceOrigin, PER_MILLION};
use super::settings::{
    effective_pricing, load, notice_lines, notice_version, save, OwnerPrice, OwnerPriceMode,
    ProviderSettings,
};
use super::transport::{Reply, Transport};
use crate::connectors::settings::NoticeAcceptance;
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::plugins::remote_provider::{
    CredentialUse, ErrorState, JoinField, PriceListSource, PriceUnit, PricingSource,
    RemoteProviderManifest, RowJoin,
};
use crate::plugins::PluginRegistry;
use crate::secret_store::{Secret, SecretKind, SecretStore, SecretStoreStatus};

const CATALOG_VERSION: u32 = 1;
/// The first wait after a failed read. It doubles up to the refresh interval.
const FIRST_RETRY: Duration = Duration::from_secs(60);
/// The shortest interval an owner may choose, so a slip of the keyboard does
/// not flood a provider.
pub const MIN_REFRESH_INTERVAL_SECONDS: u64 = 60;

/// Whether a provider can be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderState {
    /// The last read succeeded.
    Reachable,
    /// No API key, or the provider rejected it.
    MissingCredential,
    /// The provider asked to wait.
    RateLimited,
    /// The last read failed for another reason.
    ProviderError,
    /// Turned on, and not read yet.
    Unknown,
}

/// A provider's state, as last observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ProviderStatus {
    pub state: ProviderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the provider says to ask again. RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// RFC 3339.
    pub observed_at: String,
}

/// A read that failed, with its time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ReadFailure {
    pub reason: String,
    /// RFC 3339.
    pub at: String,
}

/// The catalog file: the last list and prices read from one origin.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCatalog {
    version: u32,
    base_url: String,
    /// When the list was last read. `None`: never.
    observed_at: Option<String>,
    models: Vec<RemoteModel>,
    status: Option<ProviderStatus>,
    catalog_failure: Option<ReadFailure>,
    pricing_failure: Option<ReadFailure>,
    /// Reads that failed one after another.
    #[serde(default)]
    failures: u32,
    /// When the last read finished, whatever its result.
    #[serde(default)]
    last_read_at: Option<String>,
}

impl StoredCatalog {
    fn empty(base_url: String) -> Self {
        Self {
            version: CATALOG_VERSION,
            base_url,
            observed_at: None,
            models: Vec::new(),
            status: None,
            catalog_failure: None,
            pricing_failure: None,
            failures: 0,
            last_read_at: None,
        }
    }
}

/// Where the API key in use comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    Saved,
    Environment,
}

/// Whether there is an API key. It never holds the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CredentialView {
    /// Absent when there is no key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<CredentialSource>,
    /// Why no key is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The environment variable read when no key is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Why a key cannot be saved on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct NoticeView {
    /// Pass this back to accept the notice.
    pub version: String,
    pub lines: Vec<String>,
    pub terms_url: String,
    pub privacy_policy_url: String,
    /// The owner accepted this version.
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DataControlView {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    pub options: Vec<DataControlChoice>,
    /// The option chosen. Absent: the provider's own default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DataControlChoice {
    pub id: String,
    pub label: String,
}

/// One provider, for its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RemoteProviderView {
    pub id: String,
    pub display_name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_dark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_credit: Option<String>,
    pub enabled: bool,
    pub notice: NoticeView,
    pub credential: CredentialView,
    /// The page where the owner makes a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_url: Option<String>,
    pub base_url: String,
    pub default_base_url: String,
    /// The owner may name another origin of this service.
    pub base_url_editable: bool,
    /// Absent while the provider is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ProviderStatus>,
    pub refreshing: bool,
    pub model_count: usize,
    pub priced_model_count: usize,
    /// When the model list was last read. RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_observed_at: Option<String>,
    /// Why the last read of the model list failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_failure: Option<ReadFailure>,
    pub price_source: PriceOrigin,
    /// Where prices are read; for `free`, the page that says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_source_url: Option<String>,
    /// What the last read of prices could not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_failure: Option<ReadFailure>,
    pub refresh_interval_seconds: u64,
    pub default_refresh_interval_seconds: u64,
    pub data_controls: Vec<DataControlView>,
    /// Why this provider cannot be used at all (its settings do not decode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// One catalog entry with the price that applies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RemoteCatalogEntry {
    /// The provider's facts. `pricing` is the price that applies, which may
    /// be the owner's.
    #[serde(flatten)]
    pub model: RemoteModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline_price: Option<HeadlinePrice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_price: Option<OwnerPrice>,
    /// The provider's own price, when the owner's applies instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_pricing: Option<ModelPricing>,
}

/// A provider's whole catalog, for its owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RemoteCatalogView {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ProviderStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// The model list's URL.
    pub source: String,
    pub models: Vec<RemoteCatalogEntry>,
}

/// One entry for discovery: the model with its provider's state.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredRemoteModel {
    pub provider_id: String,
    pub provider_name: String,
    pub status: ProviderStatus,
    /// When the model list was read, and from where.
    pub observed_at: String,
    pub source: String,
    /// The owner's data-handling choices, by control id.
    pub data_controls: BTreeMap<String, String>,
    pub entry: RemoteCatalogEntry,
}

impl DiscoveredRemoteModel {
    /// Why no request can be sent to the model now, as a code and a reason.
    /// `provider_error` does not count: only the provider can say it has
    /// recovered.
    pub fn unavailable(&self) -> Option<(&'static str, String)> {
        let name = &self.provider_name;
        let reason = |fallback: &str| {
            self.status
                .reason
                .clone()
                .unwrap_or_else(|| fallback.to_string())
        };
        if self.entry.model.lifecycle.as_deref() == Some(LIFECYCLE_RETIRED) {
            return Some(("retired", format!("{name} has retired this model")));
        }
        match self.status.state {
            ProviderState::MissingCredential => Some((
                "missing_credential",
                format!("{name}: {}", reason("no API key")),
            )),
            ProviderState::RateLimited => Some((
                "rate_limited",
                format!("{name}: {}", reason("the provider asked to wait")),
            )),
            _ => None,
        }
    }
}

/// A change the owner makes to one provider. Absent fields stay as they are.
#[derive(Debug, Default)]
pub struct RemoteProviderChange {
    pub enabled: Option<bool>,
    /// The notice version the owner accepts.
    pub accept_notice: Option<String>,
    pub credential: Option<CredentialChange>,
    /// `Some(None)` goes back to the manifest's origin.
    pub base_url: Option<Option<String>>,
    /// `Some(None)` goes back to the manifest's interval.
    pub refresh_interval_seconds: Option<Option<u64>>,
    /// By control id; `None` goes back to the provider's default.
    pub data_controls: BTreeMap<String, Option<String>>,
    /// By the provider's model id; `None` removes the owner's price.
    pub owner_prices: BTreeMap<String, Option<OwnerPriceInput>>,
}

#[derive(Debug)]
pub enum CredentialChange {
    Save(Secret),
    Remove,
}

/// An owner's price as entered: amounts per million tokens, or per one of
/// any other unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OwnerPriceInput {
    pub mode: OwnerPriceMode,
    pub prices: Vec<OwnerAmount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OwnerAmount {
    pub unit: PriceUnit,
    /// A decimal string, such as `0.25`.
    pub amount: String,
}

type Environment = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The remote providers. Cloning shares them.
#[derive(Clone)]
pub struct RemoteProviders {
    inner: Arc<Inner>,
}

struct Inner {
    providers: Vec<Arc<Provider>>,
    secrets: SecretStore,
    environment: Environment,
    transport: Result<Transport, String>,
    /// Counts changes, so a listener knows when to read again.
    revision: watch::Sender<u64>,
    /// Wakes the scheduler after a change.
    wake: Notify,
}

struct Provider {
    manifest: Arc<RemoteProviderManifest>,
    dir: PathBuf,
    state: Mutex<Runtime>,
    /// One read of this provider at a time.
    reading: tokio::sync::Mutex<()>,
    /// One change of its settings at a time.
    changing: tokio::sync::Mutex<()>,
}

struct Runtime {
    settings: Result<ProviderSettings, String>,
    catalog: StoredCatalog,
    /// Changes with every setting a read depends on. A read that started
    /// under an older one is dropped.
    generation: u64,
    refreshing: bool,
    /// The credential as last looked up. `None` until the first look.
    credential: Option<CredentialView>,
}

enum Key {
    Found(Secret, CredentialSource),
    Missing(String),
}

/// Everything one read needs, taken at its start.
struct ReadPlan {
    generation: u64,
    base: Url,
    key_place: KeyPlace,
    previous: StoredCatalog,
}

/// Which keys may be sent to the current origin.
struct KeyPlace {
    is_default_origin: bool,
    origin: String,
    /// The origin the saved key was entered for.
    saved_for: Option<String>,
}

fn now_text() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parsed(time: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|time| time.to_utc())
}

impl RemoteProviders {
    /// The registry's remote providers, with their files under
    /// `<launcher data>/remote-providers/`. Contacts nobody.
    pub fn new(
        registry: &PluginRegistry,
        launcher_data: &std::path::Path,
        secrets: SecretStore,
    ) -> Self {
        Self::with_manifests(
            registry.remote_providers().cloned().collect(),
            launcher_data,
            secrets,
            Arc::new(|name| std::env::var(name).ok()),
        )
    }

    /// The same, for given manifests and environment (tests).
    pub fn with_manifests(
        manifests: Vec<RemoteProviderManifest>,
        launcher_data: &std::path::Path,
        secrets: SecretStore,
        environment: Environment,
    ) -> Self {
        let providers = manifests
            .into_iter()
            .map(|manifest| {
                let dir = launcher_data.join("remote-providers").join(&manifest.id);
                Arc::new(Provider::open(Arc::new(manifest), dir))
            })
            .collect();
        Self {
            inner: Arc::new(Inner {
                providers,
                secrets,
                environment,
                transport: Transport::new(),
                revision: watch::channel(0).0,
                wake: Notify::new(),
            }),
        }
    }

    /// Changes whenever something a view shows does.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    fn provider(&self, id: &str) -> Result<&Arc<Provider>, String> {
        self.inner
            .providers
            .iter()
            .find(|provider| provider.manifest.id == id)
            .ok_or_else(|| format!("{id:?} is not a cloud provider this Pumas knows"))
    }

    /// The provider whose model ids start with `id`'s first part, for an id
    /// such as `openrouter:some/model`. The id splits at its first `:`.
    pub fn split_model_id<'a>(&self, id: &'a str) -> Option<(&RemoteProviderManifest, &'a str)> {
        let (provider, model) = id.split_once(':')?;
        self.provider(provider)
            .ok()
            .map(|provider| (provider.manifest.as_ref(), model))
    }

    pub async fn list(&self) -> Vec<RemoteProviderView> {
        let mut views = Vec::with_capacity(self.inner.providers.len());
        for provider in &self.inner.providers {
            views.push(self.view(provider).await);
        }
        views
    }

    async fn view(&self, provider: &Arc<Provider>) -> RemoteProviderView {
        let known = provider.lock().credential.clone();
        let credential = match known {
            Some(credential) => credential,
            None => self.look_up_credential(provider).await,
        };
        provider.view(credential)
    }

    /// The whole catalog of an enabled provider.
    pub fn catalog(&self, id: &str) -> Result<RemoteCatalogView, String> {
        let provider = self.provider(id)?;
        let state = provider.lock();
        let settings = state.settings.as_ref().map_err(Clone::clone)?;
        if !is_on(&provider.manifest, settings) {
            return Err(format!("{} is turned off", provider.manifest.display_name));
        }
        Ok(RemoteCatalogView {
            provider: provider.manifest.id.clone(),
            status: Some(provider.status(&state)),
            observed_at: state.catalog.observed_at.clone(),
            source: provider.catalog_source(settings),
            models: provider.entries(settings, &state.catalog),
        })
    }

    /// Every model of every enabled provider, with its provider's state. The
    /// caller applies the access policy: nothing here is granted.
    pub fn models(&self) -> Vec<DiscoveredRemoteModel> {
        self.inner
            .providers
            .iter()
            .flat_map(|provider| provider.discovered(None))
            .collect()
    }

    /// One model of an enabled provider, by its full id.
    pub fn model(&self, id: &str) -> Option<DiscoveredRemoteModel> {
        let (manifest, model) = self.split_model_id(id)?;
        self.provider(&manifest.id)
            .ok()?
            .discovered(Some(model))
            .into_iter()
            .next()
    }

    /// Applies the owner's change, all of it or none. A change that needs a
    /// new read starts one and returns without waiting for it.
    pub async fn set(
        &self,
        id: &str,
        change: RemoteProviderChange,
    ) -> Result<RemoteProviderView, String> {
        let provider = self.provider(id)?.clone();
        let manifest = provider.manifest.clone();
        let _one_at_a_time = provider.changing.lock().await;
        let before = provider.lock().settings.clone()?;
        let mut settings = before.clone();
        apply(&manifest, &mut settings, &change)?;
        provider.known_models(&change.owner_prices)?;
        let origin = base_url(&manifest, &settings).to_string();
        let new_key = change.credential.is_some();
        if new_key
            && before
                .credential_origin
                .as_ref()
                .is_some_and(|saved_for| *saved_for != origin)
        {
            // The new key replaces one for another origin. Should a later
            // step fail, it must not count as a key for that origin.
            let mut unbound = before.clone();
            unbound.credential_origin = None;
            let (dir, to_save) = (provider.dir.clone(), unbound.clone());
            blocking(move || save(&dir, &to_save)).await?;
            let mut state = provider.lock();
            state.settings = Ok(unbound);
            state.credential = None;
            state.generation += 1;
        }
        if let Some(credential) = change.credential {
            let secrets = self.inner.secrets.clone();
            let account = manifest.id.clone();
            match credential {
                CredentialChange::Save(secret) => {
                    let secret = usable_key(&secret)?;
                    blocking(move || {
                        secrets
                            .store(SecretKind::ProviderCredential, &account, &secret)
                            .map_err(|refusal| refusal.into_reason())
                    })
                    .await?;
                    settings.credential_origin = Some(origin.clone());
                }
                CredentialChange::Remove => {
                    blocking(move || {
                        secrets
                            .delete(SecretKind::ProviderCredential, &account)
                            .map_err(|refusal| refusal.into_reason())
                    })
                    .await?;
                    settings.credential_origin = None;
                }
            }
        }
        {
            let dir = provider.dir.clone();
            let to_save = settings.clone();
            blocking(move || save(&dir, &to_save)).await?;
        }
        let read_again = {
            let mut state = provider.lock();
            let moved = base_url(&manifest, &before) != base_url(&manifest, &settings);
            let was_on = is_on(&manifest, &before);
            let on = is_on(&manifest, &settings);
            if moved {
                // The old list belongs to another gateway.
                state.catalog = StoredCatalog::empty(origin);
            }
            if moved || new_key {
                state.credential = None;
            }
            let read_again = on && (!was_on || moved || new_key);
            if moved || new_key || on != was_on {
                state.generation += 1;
            }
            state.refreshing |= read_again;
            state.settings = Ok(settings);
            read_again
        };
        self.changed();
        if read_again {
            let service = self.clone();
            let provider = provider.clone();
            tokio::spawn(async move { service.read(&provider).await });
        }
        self.inner.wake.notify_one();
        Ok(self.view(&provider).await)
    }

    /// Reads an enabled provider's list and prices now, and waits for it.
    pub async fn refresh(&self, id: &str) -> Result<RemoteProviderView, String> {
        let provider = self.provider(id)?.clone();
        if !is_on(&provider.manifest, &provider.lock().settings.clone()?) {
            return Err(format!(
                "{} is turned off, so Pumas does not contact it",
                provider.manifest.display_name
            ));
        }
        self.read(&provider).await;
        self.inner.wake.notify_one();
        Ok(self.view(&provider).await)
    }

    /// Reads each enabled provider when its interval is over, until `stop`
    /// is done.
    pub async fn run(&self, stop: impl std::future::Future<Output = ()>) {
        tokio::pin!(stop);
        for provider in &self.inner.providers {
            if provider.is_on() {
                self.look_up_credential(provider).await;
            }
        }
        loop {
            let now = Utc::now();
            let mut next: Option<DateTime<Utc>> = None;
            let mut due = Vec::new();
            for provider in &self.inner.providers {
                match provider.due() {
                    Some(at) if at <= now => due.push(provider.clone()),
                    Some(at) => next = Some(next.map_or(at, |next| next.min(at))),
                    None => {}
                }
            }
            if !due.is_empty() {
                let reads = due.iter().map(|provider| self.read(provider));
                tokio::select! {
                    _ = futures::future::join_all(reads) => continue,
                    () = &mut stop => return,
                }
            }
            let wait = next.map(|next| (next - now).to_std().unwrap_or_default());
            tokio::select! {
                // An hour at most, so a clock that jumps is noticed.
                () = tokio::time::sleep(
                    wait.unwrap_or(Duration::MAX).min(Duration::from_secs(3600)),
                ) => {}
                () = self.inner.wake.notified() => {}
                () = &mut stop => return,
            }
        }
    }

    fn changed(&self) {
        self.inner.revision.send_modify(|revision| *revision += 1);
    }

    async fn look_up_credential(&self, provider: &Arc<Provider>) -> CredentialView {
        let (generation, place) = provider.key_place();
        let key = match place {
            Ok(place) => self.key(&provider.manifest, &place).await,
            Err(reason) => Key::Missing(reason),
        };
        self.remember_credential(provider, &key, generation)
    }

    fn remember_credential(
        &self,
        provider: &Provider,
        key: &Key,
        generation: u64,
    ) -> CredentialView {
        let (source, reason) = match key {
            Key::Found(_, source) => (Some(*source), None),
            Key::Missing(reason) => (None, Some(reason.clone())),
        };
        let view = CredentialView {
            source,
            reason,
            env: provider.manifest.remote.credential.env.clone(),
            store_unavailable_reason: match self
                .inner
                .secrets
                .status(SecretKind::ProviderCredential)
            {
                SecretStoreStatus::Available => None,
                SecretStoreStatus::Unavailable { reason } => Some(reason),
            },
        };
        let mut state = provider.lock();
        if state.generation == generation {
            state.credential = Some(view.clone());
        }
        view
    }

    /// The API key: the saved one, then the environment variable. Each is
    /// used only for the origin it belongs to.
    async fn key(&self, manifest: &RemoteProviderManifest, place: &KeyPlace) -> Key {
        let mut unusable = None;
        if place
            .saved_for
            .as_ref()
            .is_some_and(|saved| *saved != place.origin)
        {
            unusable = Some(format!(
                "the saved API key was entered for {}; enter one for {}",
                place.saved_for.as_deref().unwrap_or_default(),
                place.origin
            ));
        } else if place.saved_for.is_some() {
            let secrets = self.inner.secrets.clone();
            let account = manifest.id.clone();
            let loaded = blocking(move || {
                secrets
                    .load(SecretKind::ProviderCredential, &account)
                    .map_err(|refusal| refusal.into_reason())
            })
            .await;
            match loaded {
                Ok(Some(secret)) => return Key::Found(secret, CredentialSource::Saved),
                Ok(None) => {}
                Err(reason) => {
                    unusable = Some(format!("the saved API key cannot be read: {reason}"))
                }
            }
        }
        let env = manifest
            .remote
            .credential
            .env
            .as_deref()
            .filter(|_| place.is_default_origin);
        if let Some(value) = env
            .and_then(|name| (self.inner.environment)(name))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            return Key::Found(Secret::new(value), CredentialSource::Environment);
        }
        Key::Missing(match (unusable, env) {
            (Some(reason), _) => reason,
            (None, Some(name)) => format!("no API key is saved, and {name} is not set"),
            (None, None) => "no API key is saved".to_string(),
        })
    }

    /// One read of the list, the prices and, where declared, the key check.
    async fn read(&self, provider: &Arc<Provider>) {
        let _one_at_a_time = provider.reading.lock().await;
        let plan = match provider.plan() {
            Ok(plan) => plan,
            Err(_) => {
                provider.lock().refreshing = false;
                return;
            }
        };
        provider.lock().refreshing = true;
        self.changed();
        let key = self.key(&provider.manifest, &plan.key_place).await;
        self.remember_credential(provider, &key, plan.generation);
        let generation = plan.generation;
        let catalog = match &self.inner.transport {
            Ok(transport) => read_catalog(&provider.manifest, transport, &key, plan).await,
            Err(reason) => {
                let mut previous = plan.previous;
                previous.status = Some(ProviderStatus {
                    state: ProviderState::ProviderError,
                    reason: Some(reason.clone()),
                    retry_at: None,
                    observed_at: now_text(),
                });
                previous
            }
        };
        let kept = {
            let mut state = provider.lock();
            // Another read is queued when the generation moved on.
            state.refreshing = false;
            let current = state.generation == generation;
            if current {
                state.catalog = catalog.clone();
            }
            current
        };
        if kept {
            let path = provider.dir.join("catalog.json");
            let saved = blocking(move || {
                atomic_write_json(&path, &catalog, false).map_err(|error| error.to_string())
            })
            .await;
            if let Err(error) = saved {
                tracing::warn!(provider = %provider.manifest.id, %error, "Remote catalog not saved");
            }
        }
        self.changed();
    }
}

impl Provider {
    fn open(manifest: Arc<RemoteProviderManifest>, dir: PathBuf) -> Self {
        let settings = load(&dir);
        let base = settings
            .as_ref()
            .map(|settings| base_url(&manifest, settings).to_string())
            .unwrap_or_default();
        // The catalog can always be read again, so a file that does not
        // decode, or that is another origin's, is only a reason to.
        let catalog = atomic_read_json::<StoredCatalog>(&dir.join("catalog.json"))
            .unwrap_or_else(|error| {
                tracing::warn!(provider = %manifest.id, %error, "Remote catalog not readable");
                None
            })
            .filter(|catalog| catalog.version == CATALOG_VERSION && catalog.base_url == base)
            .unwrap_or_else(|| StoredCatalog::empty(base));
        Self {
            manifest,
            dir,
            state: Mutex::new(Runtime {
                settings,
                catalog,
                generation: 0,
                refreshing: false,
                credential: None,
            }),
            reading: tokio::sync::Mutex::new(()),
            changing: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Runtime> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_on(&self) -> bool {
        self.lock()
            .settings
            .as_ref()
            .is_ok_and(|settings| is_on(&self.manifest, settings))
    }

    fn key_place(&self) -> (u64, Result<KeyPlace, String>) {
        let state = self.lock();
        let place = state
            .settings
            .as_ref()
            .map_err(Clone::clone)
            .map(|settings| {
                let origin = base_url(&self.manifest, settings);
                KeyPlace {
                    is_default_origin: origin == self.manifest.remote.base_url,
                    origin: origin.to_string(),
                    saved_for: settings.credential_origin.clone(),
                }
            });
        (state.generation, place)
    }

    /// What a read needs. `Err` when the provider is off or unusable.
    fn plan(&self) -> Result<ReadPlan, String> {
        let (generation, place) = self.key_place();
        let key_place = place?;
        let state = self.lock();
        let settings = state.settings.as_ref().map_err(Clone::clone)?;
        if !is_on(&self.manifest, settings) {
            return Err(format!("{} is turned off", self.manifest.display_name));
        }
        if state.generation != generation {
            return Err("the settings changed".to_string());
        }
        Ok(ReadPlan {
            generation,
            base: Url::parse(&key_place.origin).map_err(|error| error.to_string())?,
            key_place,
            previous: state.catalog.clone(),
        })
    }

    /// When this provider is to be read next. `None` while it is off.
    fn due(&self) -> Option<DateTime<Utc>> {
        let state = self.lock();
        let settings = state.settings.as_ref().ok()?;
        if !is_on(&self.manifest, settings) {
            return None;
        }
        let catalog = &state.catalog;
        let Some(last) = catalog.last_read_at.as_deref().and_then(parsed) else {
            return Some(Utc::now());
        };
        let interval = Duration::from_secs(self.interval(settings));
        let wait = match catalog.failures {
            0 => interval,
            failures => FIRST_RETRY
                .saturating_mul(1u32 << (failures - 1).min(20))
                .min(interval),
        };
        let at = last + chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::days(1));
        let not_before = catalog
            .status
            .as_ref()
            .and_then(|status| status.retry_at.as_deref())
            .and_then(parsed);
        Some(not_before.map_or(at, |retry| at.max(retry)))
    }

    fn interval(&self, settings: &ProviderSettings) -> u64 {
        settings
            .refresh_interval_seconds
            .unwrap_or(self.manifest.remote.catalog.refresh_interval_seconds)
    }

    fn catalog_source(&self, settings: &ProviderSettings) -> String {
        format!(
            "{}{}",
            base_url(&self.manifest, settings),
            self.manifest.remote.catalog.path
        )
    }

    /// The state as last observed, unless the key is known to be gone since.
    fn status(&self, state: &Runtime) -> ProviderStatus {
        if let Some(reason) = state
            .credential
            .as_ref()
            .filter(|credential| credential.source.is_none())
            .and_then(|credential| credential.reason.clone())
        {
            return ProviderStatus {
                state: ProviderState::MissingCredential,
                reason: Some(reason),
                retry_at: None,
                observed_at: now_text(),
            };
        }
        state
            .catalog
            .status
            .clone()
            .unwrap_or_else(|| ProviderStatus {
                state: ProviderState::Unknown,
                reason: Some("not read yet".to_string()),
                retry_at: None,
                observed_at: now_text(),
            })
    }

    fn entry(&self, settings: &ProviderSettings, model: &RemoteModel) -> RemoteCatalogEntry {
        let owner = settings.owner_prices.get(&model.provider_model_id);
        let pricing = effective_pricing(model, owner, &self.manifest.remote.currency);
        let owners = pricing
            .as_ref()
            .is_some_and(|pricing| pricing.source == PriceOrigin::Owner);
        RemoteCatalogEntry {
            headline_price: pricing
                .as_ref()
                .filter(|pricing| pricing.source != PriceOrigin::Free)
                .map(|pricing| pricing.headline(Utc::now())),
            owner_price: owner.cloned(),
            provider_pricing: model.pricing.clone().filter(|_| owners),
            model: RemoteModel {
                pricing,
                ..model.clone()
            },
        }
    }

    fn entries(
        &self,
        settings: &ProviderSettings,
        catalog: &StoredCatalog,
    ) -> Vec<RemoteCatalogEntry> {
        catalog
            .models
            .iter()
            .map(|model| self.entry(settings, model))
            .collect()
    }

    fn discovered(&self, only: Option<&str>) -> Vec<DiscoveredRemoteModel> {
        let state = self.lock();
        let (Ok(settings), Some(observed_at)) = (&state.settings, &state.catalog.observed_at)
        else {
            return Vec::new();
        };
        if !is_on(&self.manifest, settings) {
            return Vec::new();
        }
        let status = self.status(&state);
        state
            .catalog
            .models
            .iter()
            .filter(|model| only.is_none_or(|only| model.provider_model_id == only))
            .map(|model| DiscoveredRemoteModel {
                provider_id: self.manifest.id.clone(),
                provider_name: self.manifest.display_name.clone(),
                status: status.clone(),
                observed_at: observed_at.clone(),
                source: self.catalog_source(settings),
                data_controls: settings.data_controls.clone(),
                entry: self.entry(settings, model),
            })
            .collect()
    }

    /// Refuses an owner's price for a model the provider does not list.
    fn known_models(
        &self,
        prices: &BTreeMap<String, Option<OwnerPriceInput>>,
    ) -> Result<(), String> {
        let state = self.lock();
        for (id, _) in prices.iter().filter(|(_, price)| price.is_some()) {
            if !state
                .catalog
                .models
                .iter()
                .any(|model| model.provider_model_id == *id)
            {
                return Err(format!(
                    "{} does not list a model {id:?}",
                    self.manifest.display_name
                ));
            }
        }
        Ok(())
    }

    fn view(&self, credential: CredentialView) -> RemoteProviderView {
        let manifest = &self.manifest;
        let remote = &manifest.remote;
        let state = self.lock();
        let unusable = state.settings.as_ref().err().cloned();
        let defaults = ProviderSettings::default();
        let settings = state.settings.as_ref().unwrap_or(&defaults);
        let on = is_on(manifest, settings);
        let accepted = settings
            .notice
            .as_ref()
            .filter(|notice| notice.version == notice_version(manifest));
        let (price_source, price_source_url) = match &remote.pricing {
            PricingSource::Catalog(_) => (PriceOrigin::Catalog, self.catalog_source(settings)),
            PricingSource::PriceList(list) => (PriceOrigin::PriceList, list.url.clone()),
            PricingSource::Free(free) => (PriceOrigin::Free, free.terms_url.clone()),
        };
        let presentation = manifest.presentation.as_ref();
        RemoteProviderView {
            id: manifest.id.clone(),
            display_name: manifest.display_name.clone(),
            description: manifest.description.clone(),
            image: presentation.and_then(|shown| shown.image.clone()),
            image_dark: presentation.and_then(|shown| shown.image_dark.clone()),
            image_credit: presentation.and_then(|shown| shown.credit.clone()),
            enabled: on,
            notice: NoticeView {
                version: notice_version(manifest),
                lines: notice_lines(manifest),
                terms_url: remote.terms.clone(),
                privacy_policy_url: remote.privacy_policy.clone(),
                accepted: accepted.is_some(),
                accepted_at: accepted.map(|notice| notice.accepted_at.clone()),
            },
            credential,
            keys_url: remote.keys_url.clone(),
            base_url: base_url(manifest, settings).to_string(),
            default_base_url: remote.base_url.clone(),
            base_url_editable: remote.base_url_override,
            status: on.then(|| self.status(&state)),
            refreshing: state.refreshing,
            model_count: state.catalog.models.len(),
            priced_model_count: state
                .catalog
                .models
                .iter()
                .filter(|model| {
                    let owner = settings.owner_prices.get(&model.provider_model_id);
                    effective_pricing(model, owner, &remote.currency).is_some()
                })
                .count(),
            catalog_observed_at: state.catalog.observed_at.clone(),
            catalog_failure: state.catalog.catalog_failure.clone(),
            price_source,
            price_source_url: Some(price_source_url),
            pricing_failure: state.catalog.pricing_failure.clone(),
            refresh_interval_seconds: self.interval(settings),
            default_refresh_interval_seconds: remote.catalog.refresh_interval_seconds,
            data_controls: remote
                .data_controls
                .iter()
                .map(|control| DataControlView {
                    id: control.id.clone(),
                    label: control.label.clone(),
                    help: control.help.clone(),
                    options: control
                        .options
                        .iter()
                        .map(|option| DataControlChoice {
                            id: option.id.clone(),
                            label: option.label.clone(),
                        })
                        .collect(),
                    selected: settings.data_controls.get(&control.id).cloned(),
                })
                .collect(),
            unavailable_reason: unusable,
        }
    }
}

/// Turned on, with the notice as it is now accepted. A notice that changed
/// turns the provider off until the owner accepts it again.
fn is_on(manifest: &RemoteProviderManifest, settings: &ProviderSettings) -> bool {
    settings.enabled
        && settings
            .notice
            .as_ref()
            .is_some_and(|notice| notice.version == notice_version(manifest))
}

fn base_url<'a>(manifest: &'a RemoteProviderManifest, settings: &'a ProviderSettings) -> &'a str {
    settings
        .base_url
        .as_deref()
        .filter(|_| manifest.remote.base_url_override)
        .unwrap_or(&manifest.remote.base_url)
}

/// The settings with the owner's change, or why it is refused.
fn apply(
    manifest: &RemoteProviderManifest,
    settings: &mut ProviderSettings,
    change: &RemoteProviderChange,
) -> Result<(), String> {
    let name = &manifest.display_name;
    if let Some(version) = &change.accept_notice {
        if *version != notice_version(manifest) {
            return Err(format!(
                "{name}'s notice has changed since it was shown; read it again and accept it"
            ));
        }
        settings.notice = Some(NoticeAcceptance {
            version: version.clone(),
            accepted_at: now_text(),
        });
    }
    if let Some(enabled) = change.enabled {
        settings.enabled = enabled;
        if enabled && !is_on(manifest, settings) {
            return Err(format!(
                "accept {name}'s notice before turning it on (accept_notice)"
            ));
        }
    }
    if let Some(origin) = &change.base_url {
        settings.base_url = match origin {
            None => None,
            Some(_) if !manifest.remote.base_url_override => {
                return Err(format!(
                    "{name} is only at {}; another address is not allowed",
                    manifest.remote.base_url
                ));
            }
            Some(origin) => {
                let origin = owner_origin(origin)?;
                (origin != manifest.remote.base_url).then_some(origin)
            }
        };
    }
    if let Some(interval) = change.refresh_interval_seconds {
        if interval.is_some_and(|seconds| seconds < MIN_REFRESH_INTERVAL_SECONDS) {
            return Err(format!(
                "the refresh interval must be at least {MIN_REFRESH_INTERVAL_SECONDS} seconds"
            ));
        }
        settings.refresh_interval_seconds = interval;
    }
    for (id, choice) in &change.data_controls {
        let control = manifest
            .remote
            .data_controls
            .iter()
            .find(|control| control.id == *id)
            .ok_or_else(|| format!("{name} has no data control {id:?}"))?;
        match choice {
            None => {
                settings.data_controls.remove(id);
            }
            Some(choice) => {
                if !control.options.iter().any(|option| option.id == *choice) {
                    return Err(format!(
                        "{name}'s data control {id:?} has no option {choice:?}"
                    ));
                }
                settings.data_controls.insert(id.clone(), choice.clone());
            }
        }
    }
    for (model, price) in &change.owner_prices {
        match price {
            None => {
                settings.owner_prices.remove(model);
            }
            Some(price) => {
                settings
                    .owner_prices
                    .insert(model.clone(), owner_price(price)?);
            }
        }
    }
    Ok(())
}

/// Another gateway as a bare origin. The key goes there, so plain `http` is
/// only for this machine.
fn owner_origin(text: &str) -> Result<String, String> {
    let refused = || {
        format!(
            "{:?} is not a server address such as https://gateway.example.org",
            text.trim()
        )
    };
    let url = Url::parse(text.trim()).map_err(|_| refused())?;
    let bare = url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none();
    if !bare || !matches!(url.scheme(), "http" | "https") {
        return Err(refused());
    }
    let is_here = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => return Err(refused()),
    };
    if url.scheme() == "http" && !is_here {
        return Err(
            "the API key would be sent unencrypted; use an https address (http is only for this \
             machine)"
                .to_string(),
        );
    }
    Ok(url.origin().ascii_serialization())
}

fn owner_price(input: &OwnerPriceInput) -> Result<OwnerPrice, String> {
    if input.prices.is_empty() {
        return Err("enter at least one price".to_string());
    }
    let mut units = HashSet::new();
    let prices = input
        .prices
        .iter()
        .map(|entered| {
            if !units.insert(entered.unit) {
                return Err("enter one price for each unit".to_string());
            }
            let per = if entered.unit.is_token() {
                PER_MILLION
            } else {
                1
            };
            Amount::parse(entered.amount.trim())
                .and_then(|amount| Price::new(entered.unit, per, amount, None))
                .ok_or_else(|| format!("{:?} is not an amount such as 0.25", entered.amount.trim()))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(OwnerPrice {
        mode: input.mode,
        prices,
        entered_at: now_text(),
    })
}

/// The key without surrounding space. The reason never holds it.
fn usable_key(secret: &Secret) -> Result<Secret, String> {
    let key = secret.expose().trim();
    if key.is_empty() || !key.chars().all(|ch| ch.is_ascii_graphic()) {
        return Err("the API key must be one word of plain characters".to_string());
    }
    Ok(Secret::new(key))
}

/// Runs a keychain or file operation off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(format!("the operation stopped: {error}")))
}

/// What an answer that is no success means, by the manifest's error map. The
/// provider's own words are left out: they can repeat part of the key.
fn status_of(manifest: &RemoteProviderManifest, reply: &Reply) -> ProviderStatus {
    let body = reply.text();
    let rule = manifest.pipeline.errors.iter().find(|rule| {
        rule.status == reply.status
            && rule
                .body_contains
                .as_ref()
                .is_none_or(|text| body.contains(text.as_str()))
    });
    let (state, reason) = match rule {
        Some(rule) => (
            match rule.state {
                ErrorState::MissingCredential => ProviderState::MissingCredential,
                ErrorState::RateLimited => ProviderState::RateLimited,
                ErrorState::ProviderError => ProviderState::ProviderError,
            },
            format!("{} (HTTP {})", rule.reason, reply.status),
        ),
        None => (
            ProviderState::ProviderError,
            format!("the provider answered HTTP {}", reply.status),
        ),
    };
    ProviderStatus {
        state,
        reason: Some(reason),
        retry_at: reply
            .retry_at
            .filter(|_| state == ProviderState::RateLimited)
            .map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true)),
        observed_at: now_text(),
    }
}

fn provider_error(reason: String) -> ProviderStatus {
    ProviderStatus {
        state: ProviderState::ProviderError,
        reason: Some(reason),
        retry_at: None,
        observed_at: now_text(),
    }
}

/// The headers of a request to the provider's own origin.
fn api_headers(
    manifest: &RemoteProviderManifest,
    key: Option<&Secret>,
) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    let mut add = |name: &str, value: &str, sensitive: bool| -> Result<(), String> {
        let invalid = || format!("the header {name} cannot be sent");
        let name = HeaderName::try_from(name).map_err(|_| invalid())?;
        let mut value = HeaderValue::try_from(value).map_err(|_| invalid())?;
        value.set_sensitive(sensitive);
        headers.insert(name, value);
        Ok(())
    };
    for (name, value) in &manifest.remote.headers {
        add(name, value, false)?;
    }
    if let Some(key) = key {
        let credential = &manifest.remote.credential;
        let value = zeroize::Zeroizing::new(match &credential.scheme {
            Some(scheme) => format!("{scheme} {}", key.expose()),
            None => key.expose().to_string(),
        });
        add(&credential.header, &value, true)?;
    }
    Ok(headers)
}

/// `path` on `base`, never on another origin.
fn api_url(base: &Url, path: &str) -> Result<Url, String> {
    let url = base.join(path).map_err(|error| error.to_string())?;
    if url.origin() != base.origin() {
        return Err(format!("{path:?} is not a path of {base}"));
    }
    Ok(url)
}

async fn read_catalog(
    manifest: &RemoteProviderManifest,
    transport: &Transport,
    key: &Key,
    plan: ReadPlan,
) -> StoredCatalog {
    let mut next = plan.previous;
    let list_needs_key = manifest.remote.catalog.credential == CredentialUse::Required;
    let missing = match key {
        Key::Missing(reason) => Some(ProviderStatus {
            state: ProviderState::MissingCredential,
            reason: Some(reason.clone()),
            retry_at: None,
            observed_at: now_text(),
        }),
        Key::Found(..) => None,
    };
    let secret = match key {
        Key::Found(secret, _) => Some(secret),
        Key::Missing(_) => None,
    };
    if let Some(status) = missing.as_ref().filter(|_| list_needs_key) {
        next.status = Some(status.clone());
        next.failures = 0;
        next.last_read_at = Some(now_text());
        return next;
    }
    let sent = secret.filter(|_| list_needs_key);
    let status = match read_list(manifest, transport, &plan.base, sent).await {
        Ok((entries, left_out)) => {
            let observed_at = now_text();
            let (models, pricing_failure) = price(
                manifest,
                transport,
                &plan.base,
                entries,
                &next.models,
                &observed_at,
            )
            .await;
            next.models = models;
            next.pricing_failure = pricing_failure;
            next.catalog_failure = left_out.map(|reason| ReadFailure {
                reason,
                at: observed_at.clone(),
            });
            next.observed_at = Some(observed_at);
            match (missing, &manifest.remote.availability_probe) {
                (Some(missing), _) => missing,
                (None, Some(probe)) => {
                    check_key(manifest, transport, &plan.base, &probe.path, secret).await
                }
                (None, None) => reachable(),
            }
        }
        Err(status) => {
            next.catalog_failure = Some(ReadFailure {
                reason: status.reason.clone().unwrap_or_default(),
                at: status.observed_at.clone(),
            });
            next.failures = next.failures.saturating_add(1);
            next.last_read_at = Some(now_text());
            next.status = Some(missing.unwrap_or(status));
            return next;
        }
    };
    next.failures = match status.state {
        ProviderState::ProviderError | ProviderState::RateLimited => {
            next.failures.saturating_add(1)
        }
        _ => 0,
    };
    next.status = Some(status);
    next.last_read_at = Some(now_text());
    next
}

fn reachable() -> ProviderStatus {
    ProviderStatus {
        state: ProviderState::Reachable,
        reason: None,
        retry_at: None,
        observed_at: now_text(),
    }
}

/// The authenticated read that shows whether the key works.
async fn check_key(
    manifest: &RemoteProviderManifest,
    transport: &Transport,
    base: &Url,
    path: &str,
    key: Option<&Secret>,
) -> ProviderStatus {
    let answer = async {
        let headers = api_headers(manifest, key)?;
        transport.get(api_url(base, path)?, headers).await
    }
    .await;
    match answer {
        Ok(reply) if reply.is_success() => reachable(),
        Ok(reply) => status_of(manifest, &reply),
        Err(reason) => provider_error(reason),
    }
}

/// Every page of the list, or nothing. The text says which entries were left
/// out.
async fn read_list(
    manifest: &RemoteProviderManifest,
    transport: &Transport,
    base: &Url,
    key: Option<&Secret>,
) -> Result<(Vec<(RemoteModel, Value)>, Option<String>), ProviderStatus> {
    let catalog = &manifest.remote.catalog;
    let headers = api_headers(manifest, key).map_err(provider_error)?;
    let mut url = api_url(base, &catalog.path).map_err(provider_error)?;
    for (name, value) in &catalog.query {
        url.query_pairs_mut().append_pair(name, value);
    }
    let mut found: Vec<(RemoteModel, Value)> = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut left_out: Vec<String> = Vec::new();
    loop {
        let mut page = url.clone();
        if let (Some(cursor), Some(pagination)) = (&cursor, &catalog.pagination) {
            page.query_pairs_mut()
                .append_pair(&pagination.parameter, cursor);
        }
        let reply = transport
            .get(page, headers.clone())
            .await
            .map_err(provider_error)?;
        if !reply.is_success() {
            return Err(status_of(manifest, &reply));
        }
        let unknown = || provider_error("the model list is not in a form Pumas knows".to_string());
        let body: Value = serde_json::from_slice(&reply.body).map_err(|_| unknown())?;
        let entries = match body.pointer(&catalog.entries) {
            Some(Value::Array(entries)) => entries,
            // Go services write an empty list as null.
            Some(Value::Null) => &Vec::new(),
            _ => return Err(unknown()),
        };
        for entry in entries {
            match read_entry(&manifest.id, &catalog.fields, entry) {
                Ok(model) => {
                    if seen.insert(model.id.clone()) {
                        found.push((model, entry.clone()));
                    } else {
                        left_out.push(format!("{:?} is listed twice", model.provider_model_id));
                    }
                }
                Err(reason) => left_out.push(reason),
            }
        }
        let Some(pagination) = &catalog.pagination else {
            break;
        };
        let more = pagination
            .more
            .as_ref()
            .is_none_or(|more| body.pointer(more).and_then(Value::as_bool) == Some(true));
        let next = body
            .pointer(&pagination.cursor)
            .and_then(Value::as_str)
            .filter(|cursor| more && !cursor.is_empty());
        let Some(next) = next else { break };
        if !cursors.insert(next.to_string()) {
            return Err(provider_error(
                "the model list repeats a page, so it never ends".to_string(),
            ));
        }
        cursor = Some(next.to_string());
    }
    let left_out = (!left_out.is_empty()).then(|| {
        format!(
            "{} of the list's entries were left out: {}",
            left_out.len(),
            left_out[0]
        )
    });
    Ok((found, left_out))
}

/// Each entry with its price. A price that cannot be read now keeps the last
/// one, with why.
async fn price(
    manifest: &RemoteProviderManifest,
    transport: &Transport,
    base: &Url,
    entries: Vec<(RemoteModel, Value)>,
    previous: &[RemoteModel],
    observed_at: &str,
) -> (Vec<RemoteModel>, Option<ReadFailure>) {
    let mut failure: Option<String> = None;
    let mut page_problems = false;
    let (origin, source_url, readings): (PriceOrigin, String, Vec<PriceReading>) =
        match &manifest.remote.pricing {
            PricingSource::Free(free) => {
                let models = entries
                    .into_iter()
                    .map(|(model, _)| RemoteModel {
                        pricing: Some(ModelPricing {
                            source: PriceOrigin::Free,
                            source_url: Some(free.terms_url.clone()),
                            currency: manifest.remote.currency.clone(),
                            observed_at: observed_at.to_string(),
                            prices: Vec::new(),
                            unread: Vec::new(),
                            stale_reason: None,
                        }),
                        ..model
                    })
                    .collect();
                return (models, None);
            }
            PricingSource::Catalog(map) => (
                PriceOrigin::Catalog,
                api_url(base, &manifest.remote.catalog.path)
                    .map(String::from)
                    .unwrap_or_default(),
                entries
                    .iter()
                    .map(|(_, entry)| read_prices(entry, map))
                    .collect(),
            ),
            PricingSource::PriceList(list) => {
                let readings = match read_price_list(transport, list).await {
                    Err(reason) => {
                        let reason = format!("the price list could not be read: {reason}");
                        failure = Some(reason.clone());
                        vec![PriceReading::Unreadable(reason); entries.len()]
                    }
                    Ok(reading) => {
                        page_problems = !reading.problems.is_empty();
                        failure = page_problems.then(|| reading.problems.join("; "));
                        join_rows(&reading, list, &entries)
                    }
                };
                (PriceOrigin::PriceList, list.url.clone(), readings)
            }
        };
    let last: HashMap<&str, &ModelPricing> = previous
        .iter()
        .filter_map(|model| Some((model.id.as_str(), model.pricing.as_ref()?)))
        .collect();
    let models = entries
        .into_iter()
        .zip(readings)
        .map(|((mut model, _), reading)| {
            let last = last.get(model.id.as_str()).copied();
            let (pricing, reason) = match reading {
                PriceReading::None(reason) => (None, Some(reason)),
                PriceReading::Unreadable(reason) => match last {
                    Some(last) => (Some(stale(last, reason)), None),
                    None => (None, Some(reason)),
                },
                PriceReading::Prices { prices, unread } => {
                    let read = ModelPricing {
                        source: origin,
                        source_url: Some(source_url.clone()),
                        currency: manifest.remote.currency.clone(),
                        observed_at: observed_at.to_string(),
                        prices,
                        unread,
                        stale_reason: None,
                    };
                    match last.and_then(|last| Some((last, lost(last, &read, page_problems)?))) {
                        Some((last, reason)) => (Some(stale(last, reason)), None),
                        None => (Some(read), None),
                    }
                }
            };
            model.pricing = pricing;
            model.pricing_reason = reason;
            model
        })
        .collect();
    let failure = failure.map(|reason| ReadFailure {
        reason,
        at: observed_at.to_string(),
    });
    (models, failure)
}

fn stale(last: &ModelPricing, reason: String) -> ModelPricing {
    ModelPricing {
        stale_reason: Some(reason),
        ..last.clone()
    }
}

/// Why `read` is worse than `last`: a price that was there is gone, and this
/// time part of the source could not be read.
fn lost(last: &ModelPricing, read: &ModelPricing, page_problems: bool) -> Option<String> {
    let new_notes: Vec<&String> = read
        .unread
        .iter()
        .filter(|note| !last.unread.contains(note))
        .collect();
    let gone = last.prices.iter().any(|price| {
        !read
            .prices
            .iter()
            .any(|now| now.unit == price.unit && now.condition == price.condition)
    });
    if !gone {
        return None;
    }
    match new_notes.first() {
        Some(note) => Some(format!("part of the price could not be read: {note}")),
        None => page_problems.then(|| "part of the price list could not be read".to_string()),
    }
}

/// The page, fetched without the key or any header of the provider's API.
async fn read_price_list(
    transport: &Transport,
    list: &PriceListSource,
) -> Result<PriceListReading, String> {
    let url = Url::parse(&list.url).map_err(|error| error.to_string())?;
    let host = url.host_str().unwrap_or_default().to_string();
    let reply = transport.get(url, HeaderMap::new()).await?;
    if !reply.is_success() {
        return Err(format!("{host} answered HTTP {}", reply.status));
    }
    let text = reply.text();
    let reading = match &list.rows {
        Some(rows) => price_list::read_rows(&text, list.format, rows),
        None => gemini::read_price_list(&text, list.format),
    };
    if reading.rows.is_empty() {
        return Err(if reading.problems.is_empty() {
            "it has no prices".to_string()
        } else {
            reading.problems.join("; ")
        });
    }
    Ok(reading)
}

fn join_rows(
    reading: &PriceListReading,
    list: &PriceListSource,
    entries: &[(RemoteModel, Value)],
) -> Vec<PriceReading> {
    // A family adapter names its rows by model id.
    let by_id = RowJoin {
        field: JoinField::Id,
        without_tag: false,
    };
    let by = list.rows.as_ref().map_or(&by_id, |rows| &rows.join);
    let keys: Vec<_> = entries
        .iter()
        .map(|(model, _)| (model.provider_model_id.as_str(), model.name.as_deref()))
        .collect();
    price_list::join(reading, by, &keys)
        .into_iter()
        .map(|row| match row {
            Err(reason) => PriceReading::Unreadable(reason),
            Ok(PricedRow { prices, unread }) if prices.is_empty() => {
                if unread.is_empty() {
                    PriceReading::None("the price list states no price for it".to_string())
                } else {
                    PriceReading::Unreadable(unread.join("; "))
                }
            }
            Ok(row) => PriceReading::Prices {
                prices: row.prices.clone(),
                unread: row.unread.clone(),
            },
        })
        .collect()
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
