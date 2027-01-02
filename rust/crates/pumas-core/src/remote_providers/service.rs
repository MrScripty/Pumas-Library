//! The remote providers a build ships, their settings, states and catalogs
//! (ADR 0018 sections 3 to 5).
//!
//! Nothing contacts a provider until its owner turns it on, which needs the
//! notice accepted. After that its model list and prices are read when it is
//! turned on, at its refresh interval, and when the owner asks. A read that
//! fails keeps the last list and prices with their age.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, SubsecRound, Utc};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Notify};
use url::Url;

use super::catalog::{
    charges_unasked, read_entry, read_prices, PriceReading, RemoteModel, LIFECYCLE_RETIRED,
};
use super::gemini;
use super::price_list::{self, PriceListReading, PricedRow};
use super::pricing::{
    clipped, with_unreadable, Amount, HeadlinePrice, Missing, ModelPricing, Price, PriceOrigin,
    Slot, Unread, PER_MILLION,
};
use super::settings::{
    effective_pricing, load, notice_lines, notice_version, save, OwnerPrice, OwnerPriceMode,
    ProviderSettings,
};
use super::sharing::SharedWith;
use super::transport::{is_here, Reply, Transport, MAX_BODY};
use crate::connectors::settings::NoticeAcceptance;
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::plugins::remote_provider::{
    CredentialUse, ErrorState, JoinField, PriceListSource, PriceUnit, PricingSource,
    RemoteProviderManifest, RowJoin,
};
use crate::plugins::PluginRegistry;
use crate::secret_store::{Secret, SecretKind, SecretStore, SecretStoreStatus};

const CATALOG_VERSION: u32 = 2;
/// The first wait after a failed read. It doubles up to the refresh interval.
const FIRST_RETRY: Duration = Duration::from_secs(60);
/// A whole read ends by then, however many pages the provider sends. The
/// largest list and price page take seconds.
const READ_LIMIT: Duration = Duration::from_secs(600);
/// How long a stop waits for a change that has started. One that waits on a
/// keychain prompt can take as long as the owner likes.
const CHANGE_GRACE: Duration = Duration::from_secs(5);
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
pub(super) struct StoredCatalog {
    version: u32,
    base_url: String,
    /// When the list was last read. `None`: never.
    observed_at: Option<String>,
    pub(super) models: Vec<RemoteModel>,
    pub(super) status: Option<ProviderStatus>,
    catalog_failure: Option<ReadFailure>,
    pricing_failure: Option<ReadFailure>,
    /// Reads that failed one after another.
    #[serde(default)]
    failures: u32,
    /// Whether the last of them failed for the price list alone.
    #[serde(default)]
    only_prices_failed: bool,
    /// When the last read finished, whatever its result.
    #[serde(default)]
    last_read_at: Option<String>,
    /// When the site with the price list says to ask again.
    #[serde(default)]
    pricing_retry_at: Option<String>,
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
            only_prices_failed: false,
            last_read_at: None,
            pricing_retry_at: None,
        }
    }

    /// Until when the provider asked not to be contacted. `None` when that is
    /// over.
    pub(super) fn waits_until(&self) -> Option<DateTime<Utc>> {
        still_ahead(self.status.as_ref()?.retry_at.as_deref())
    }

    /// The same for the site with its price list. It holds back only that.
    fn prices_wait_until(&self) -> Option<DateTime<Utc>> {
        still_ahead(self.pricing_retry_at.as_deref())
    }

    /// Records a read that got no list. `status` is what to show: a missing
    /// key says more than what failed without it.
    fn failed(&mut self, why: &ProviderStatus, status: ProviderStatus) {
        let reason = why.reason.clone().unwrap_or_default();
        self.outdate_prices(&format!("the model list could not be read: {reason}"));
        self.catalog_failure = Some(ReadFailure {
            reason,
            at: why.observed_at.clone(),
        });
        self.failures = self.failures.saturating_add(1);
        self.only_prices_failed = false;
        self.last_read_at = Some(now_text());
        self.status = Some(status);
    }

    /// Prices are read together with the list, so without one the last are
    /// no longer current. That a provider is free is no price.
    fn outdate_prices(&mut self, reason: &str) {
        for pricing in self.models.iter_mut().filter_map(|m| m.pricing.as_mut()) {
            if pricing.source != PriceOrigin::Free {
                pricing.stale_reason = Some(clipped(reason));
            }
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
    /// The origin a saved key was entered for, whether or not that key is the
    /// one in use. Absent when none is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_for: Option<String>,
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
    /// Why the last read of the model list failed, or what it left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_failure: Option<ReadFailure>,
    /// The currency of this provider's prices, as a three-letter code.
    pub currency: String,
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
    /// The provider charges nothing, as far as it says: not by a price of the
    /// owner's, and not for a model that does paid work nobody asked for.
    #[serde(default)]
    pub free: bool,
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
    /// What holds for this model: its provider's state, or that the provider
    /// asked to leave this model alone for longer.
    pub status: ProviderStatus,
    /// Until when the provider asked to be left alone altogether. RFC 3339.
    pub provider_retry_at: Option<String>,
    /// When the model list was read, and from where.
    pub observed_at: String,
    pub source: String,
    /// The owner's data-handling choices, by control id.
    pub data_controls: BTreeMap<String, String>,
    pub entry: RemoteCatalogEntry,
}

impl DiscoveredRemoteModel {
    /// Whether the provider asked to leave this model alone for longer than its
    /// others.
    pub fn waits_alone(&self) -> bool {
        self.status.retry_at != self.provider_retry_at
    }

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
            // Without a stated time the next request is sent.
            ProviderState::RateLimited if self.status.retry_at.is_some() => Some((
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
    /// The notice version the owner accepts about sharing this provider's
    /// models through a connector.
    pub accept_sharing_notice: Option<(SharedWith, String)>,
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
}

pub(super) struct Provider {
    pub(super) manifest: Arc<RemoteProviderManifest>,
    dir: PathBuf,
    state: Mutex<Runtime>,
    /// One read of this provider at a time.
    reading: tokio::sync::Mutex<()>,
    /// One change of its settings at a time.
    changing: Arc<tokio::sync::Mutex<()>>,
    /// Wakes the scheduler after a change or a read.
    pub(super) wake: Notify,
    /// Makes the next save fail once its file is in place.
    #[cfg(test)]
    fail_next_save: Arc<AtomicBool>,
}

/// The scheduler looks at the time at least this often, so a clock that jumps is
/// noticed.
const LONGEST_SLEEP: Duration = Duration::from_secs(3600);

/// A rate limit of one model that was reached.
pub(super) struct ModelWait {
    pub(super) until: DateTime<Utc>,
    pub(super) reason: String,
}

pub(super) struct Runtime {
    pub(super) settings: Result<ProviderSettings, String>,
    pub(super) catalog: StoredCatalog,
    /// The models the provider asked to leave alone for a while, by its id for
    /// them. Kept in memory only: they are short.
    pub(super) model_waits: BTreeMap<String, ModelWait>,
    /// Changes with every setting a read depends on. A read that started
    /// under an older one stops there and begins again.
    generation: watch::Sender<u64>,
    /// The generation of the last read that was finished.
    read_generation: Option<u64>,
    refreshing: bool,
    /// Pumas is shutting down, so no read starts.
    stopped: bool,
    /// The credential as last looked up. `None` until the first look.
    credential: Option<CredentialView>,
}

impl Runtime {
    pub(super) fn generation(&self) -> u64 {
        *self.generation.borrow()
    }

    /// Stops a read that is under way. After this, no request is started
    /// with the settings or the key as they were.
    fn outdate(&mut self) {
        self.generation.send_modify(|generation| *generation += 1);
    }
}

/// Why a provider is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Because {
    /// The owner asked.
    Asked,
    /// A setting changed.
    Changed,
    /// Its interval is over.
    Due,
}

pub(super) enum Key {
    Found(Secret, CredentialSource),
    Missing(String),
}

/// Everything one read needs, taken at its start.
pub(super) struct ReadPlan {
    pub(super) generation: u64,
    pub(super) base: Url,
    pub(super) key_place: KeyPlace,
    previous: StoredCatalog,
}

/// Which keys may be sent to the current origin.
pub(super) struct KeyPlace {
    is_default_origin: bool,
    origin: String,
    /// The origin the saved key was entered for.
    saved_for: Option<String>,
}

pub(super) fn time_text(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// When a provider can be asked again, never before the time it said.
pub(super) fn retry_text(time: DateTime<Utc>) -> String {
    let whole = time.trunc_subsecs(0);
    time_text(match whole < time {
        true => whole + chrono::TimeDelta::seconds(1),
        false => whole,
    })
}

pub(super) fn now_text() -> String {
    time_text(Utc::now())
}

pub(super) fn still_ahead(time: Option<&str>) -> Option<DateTime<Utc>> {
    time.and_then(parsed).filter(|time| *time > Utc::now())
}

/// A time as a person reads it.
fn shown_time(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%d %H:%M:%S UTC").to_string()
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
            }),
        }
    }

    /// Changes whenever something a view shows does.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    pub(super) fn provider(&self, id: &str) -> Result<&Arc<Provider>, String> {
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

    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        self.inner.providers.iter().map(|it| &*it.manifest.id)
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
        let service = self.clone();
        // A change writes in two places, so once it has its turn it runs to its
        // end even when the caller goes away, and a stop waits for it.
        let turn = provider.changing.clone().lock_owned().await;
        tokio::spawn(async move { service.set_whole(&provider, change, turn).await })
            .await
            .unwrap_or_else(|error| Err(format!("the change stopped: {error}")))
    }

    async fn set_whole(
        &self,
        provider: &Arc<Provider>,
        change: RemoteProviderChange,
        turn: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<RemoteProviderView, String> {
        let manifest = provider.manifest.clone();
        let before = provider.lock().settings.clone()?;
        let mut settings = before.clone();
        apply(&manifest, &mut settings, &change)?;
        provider.known_models(&change.owner_prices)?;
        // Every reason to refuse comes before the first thing that changes.
        let credential = match change.credential {
            Some(CredentialChange::Save(secret)) => {
                Some(CredentialChange::Save(usable_key(&secret)?))
            }
            other => other,
        };
        let origin = base_url(&manifest, &settings).to_string();
        let new_key = credential.is_some();
        match credential {
            None => provider.save_over(&settings, &before).await?,
            Some(credential) => {
                settings.credential_origin = match &credential {
                    CredentialChange::Save(_) => Some(origin.clone()),
                    CredentialChange::Remove => None,
                };
                self.write_both(provider, credential, &before, &settings)
                    .await?;
            }
        }
        let mut without_wait = None;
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
                // Another key or gateway has no such wait.
                state.model_waits.clear();
                let status = state.catalog.status.as_mut();
                if status.is_some_and(|status| status.retry_at.take().is_some()) {
                    without_wait = Some(state.catalog.clone());
                }
            }
            // Turning a provider on does not cut a wait it asked for short.
            let read_again =
                on && (moved || new_key || (!was_on && state.catalog.waits_until().is_none()));
            if moved || new_key || on != was_on {
                state.outdate();
            }
            state.refreshing |= read_again;
            state.settings = Ok(settings);
            read_again
        };
        // A provider that is off is not read again, which would save this.
        if let Some(catalog) = without_wait {
            provider.save_catalog(catalog).await;
        }
        self.start(provider, read_again);
        // Showing the key's state can wait for the keychain.
        drop(turn);
        Ok(self.view(provider).await)
    }

    /// Tells listeners and the scheduler, and starts a read where wanted.
    fn start(&self, provider: &Arc<Provider>, read: bool) {
        self.changed();
        if read {
            let (service, provider) = (self.clone(), provider.clone());
            tokio::spawn(async move { service.read(&provider, Because::Changed).await });
        }
        provider.wake.notify_one();
    }

    /// Writes the key to the keychain and the settings to their file. When
    /// the second fails, the first is undone.
    async fn write_both(
        &self,
        provider: &Arc<Provider>,
        credential: CredentialChange,
        before: &ProviderSettings,
        after: &ProviderSettings,
    ) -> Result<(), String> {
        let id = &provider.manifest.id;
        let origin = base_url(&provider.manifest, after);
        let previous = self.saved_key(id).await;
        // The new key replaces one for another origin. Should a later step
        // fail, it must not count as a key for that origin.
        let unbound = before
            .credential_origin
            .as_ref()
            .is_some_and(|saved_for| saved_for != origin);
        let mut in_use = before.clone();
        if unbound {
            // Without the old key a failure could not be undone.
            if let (Err(reason), CredentialChange::Save(_)) = (&previous, &credential) {
                return Err(format!(
                    "the saved API key could not be read, so it was not replaced: {reason}"
                ));
            }
            in_use.credential_origin = None;
            provider.save_over(&in_use, before).await?;
            provider.use_settings(in_use.clone());
        }
        let wanted = match credential {
            CredentialChange::Save(secret) => Some(secret),
            CredentialChange::Remove => None,
        };
        let written = match self.write_key(id, wanted).await {
            // Not `before`, which would give the new key to the old origin.
            Ok(()) => provider.save_over(after, &in_use).await,
            Err(reason) => Err(reason),
        };
        let Err(reason) = written else {
            return Ok(());
        };
        let restored = async {
            let previous = previous?;
            if unbound {
                // The file may name the new origin by now, and the old key
                // must not count as a key for that one either.
                provider.save(&in_use).await?;
            }
            let saved = self.saved_key(id).await?;
            let text = |key: &Option<Secret>| key.as_ref().map(|key| key.expose().to_string());
            if text(&saved) != text(&previous) {
                self.write_key(id, previous).await?;
            }
            if unbound {
                provider.save(before).await?;
            }
            Ok::<_, String>(())
        }
        .await;
        if restored.is_ok() {
            provider.use_settings(before.clone());
        } else {
            // What the keychain holds now is looked up again.
            let settings = provider.lock().settings.clone()?;
            provider.use_settings(settings);
        }
        let read = {
            let mut state = provider.lock();
            let read = is_on(&provider.manifest, before) && state.catalog.waits_until().is_none();
            state.refreshing |= read;
            read
        };
        self.start(provider, read);
        Err(match (restored, before.credential_origin.is_some()) {
            (Err(_), true) if unbound => {
                format!("{reason}; the API key from before must be entered again")
            }
            (Err(_), true) => format!("{reason}; check the API key, it may have changed"),
            _ => reason,
        })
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
        let waits_until = provider.lock().catalog.waits_until();
        if let Some(until) = waits_until {
            return Err(format!(
                "{} asked not to be contacted before {}; Pumas reads it again after that",
                provider.manifest.display_name,
                shown_time(until)
            ));
        }
        // The read goes on when the caller goes away: others may show it.
        let (service, reads) = (self.clone(), provider.clone());
        tokio::spawn(async move { service.read(&reads, Because::Asked).await })
            .await
            .map_err(|error| format!("the read stopped: {error}"))?;
        Ok(self.view(&provider).await)
    }

    /// Reads each enabled provider when its interval is over, until `stop`
    /// is done. One that is slow, or waits on the keychain, holds up neither
    /// the others nor the stop. When this returns, no read is under way,
    /// whoever asked for it, and none starts again.
    pub async fn run(&self, stop: impl std::future::Future<Output = ()>) {
        let schedules = self
            .inner
            .providers
            .iter()
            .map(|provider| self.schedule(provider));
        let all = async {
            futures::future::join_all(schedules).await;
            // Without providers there is still a stop to wait for.
            std::future::pending::<()>().await;
        };
        tokio::pin!(all);
        tokio::select! {
            () = stop => {}
            () = &mut all => {}
        }
        // The schedules go on meanwhile, for one can be writing its catalog.
        tokio::select! {
            () = self.end_reads() => {}
            () = &mut all => {}
        }
    }

    async fn end_reads(&self) {
        for provider in &self.inner.providers {
            let mut state = provider.lock();
            state.stopped = true;
            state.outdate();
        }
        let changes = self.inner.providers.iter().map(|p| p.changing.lock());
        let changes = futures::future::join_all(changes);
        if tokio::time::timeout(CHANGE_GRACE, changes).await.is_err() {
            tracing::warn!("A change to a cloud provider's settings did not end in time");
        }
        for provider in &self.inner.providers {
            drop(provider.reading.lock().await);
        }
    }

    async fn schedule(&self, provider: &Arc<Provider>) {
        if provider.is_on() {
            self.look_up_credential(provider).await;
        }
        loop {
            let opens_in = self.end_model_waits(provider);
            let now = Utc::now();
            let wait = match provider.due() {
                Some(at) if at <= now => {
                    self.read_when_due(provider).await;
                    continue;
                }
                Some(at) => (at - now).to_std().unwrap_or_default(),
                None => LONGEST_SLEEP,
            };
            tokio::select! {
                () = tokio::time::sleep(wait.min(opens_in)) => {}
                () = provider.wake.notified() => {}
            }
        }
    }

    /// Reads the provider's list, and meanwhile tells when a model's wait ends:
    /// a slow provider can take minutes.
    async fn read_when_due(&self, provider: &Arc<Provider>) {
        let mut read = std::pin::pin!(self.read(provider, Because::Due));
        loop {
            let opens_in = self.end_model_waits(provider);
            tokio::select! {
                () = &mut read => return,
                () = tokio::time::sleep(opens_in) => {}
                // Whatever else changed is looked at after the read.
                () = provider.wake.notified() => {}
            }
        }
    }

    /// Tells it if the waits of models are over, and returns how long to sleep
    /// at most until the next one is.
    fn end_model_waits(&self, provider: &Provider) -> Duration {
        let now = Utc::now();
        let (ended, next) = provider.end_model_waits(now);
        if ended {
            self.changed();
        }
        next.map_or(LONGEST_SLEEP, |at| {
            let left = (at - now).to_std().unwrap_or_default();
            left.min(LONGEST_SLEEP)
        })
    }

    pub(super) fn transport(&self) -> Result<&Transport, String> {
        self.inner.transport.as_ref().map_err(Clone::clone)
    }

    pub(super) fn changed(&self) {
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
        let saved_for = provider
            .lock()
            .settings
            .as_ref()
            .ok()
            .and_then(|settings| settings.credential_origin.clone());
        let view = CredentialView {
            source,
            reason,
            saved_for,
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
        if state.generation() == generation {
            state.credential = Some(view.clone());
        }
        view
    }

    /// The API key: the saved one, then the environment variable. Each is
    /// used only for the origin it belongs to.
    pub(super) async fn key(&self, manifest: &RemoteProviderManifest, place: &KeyPlace) -> Key {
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
            match self.saved_key(&manifest.id).await {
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

    async fn saved_key(&self, account: &str) -> Result<Option<Secret>, String> {
        let account = account.to_string();
        self.inner
            .secrets
            .blocking(move |secrets| secrets.load(SecretKind::ProviderCredential, &account))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|refusal| refusal.into_reason())
    }

    /// Saves the key, or removes it.
    async fn write_key(&self, account: &str, key: Option<Secret>) -> Result<(), String> {
        let account = account.to_string();
        self.inner
            .secrets
            .blocking(move |secrets| match &key {
                Some(key) => secrets.store(SecretKind::ProviderCredential, &account, key),
                None => secrets.delete(SecretKind::ProviderCredential, &account),
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|refusal| refusal.into_reason())
    }

    /// One read of the list, the prices and, where declared, the key check.
    /// A setting that changes meanwhile ends it before its next request, and
    /// it begins again with the new settings, or stays off.
    async fn read(&self, provider: &Arc<Provider>, because: Because) {
        let _one_at_a_time = provider.reading.lock().await;
        let already_done = match because {
            // Another read may have been first at the lock.
            Because::Asked => provider.lock().catalog.waits_until().is_some(),
            Because::Changed => {
                let state = provider.lock();
                state.read_generation == Some(state.generation())
            }
            Because::Due => provider.due().is_none_or(|at| at > Utc::now()),
        };
        if !already_done {
            while let Ok(plan) = provider.plan() {
                let started = {
                    let mut state = provider.lock();
                    !std::mem::replace(&mut state.refreshing, true)
                };
                if started {
                    self.changed();
                }
                let generation = plan.generation;
                let mut generations = provider.lock().generation.subscribe();
                let outdated = async move {
                    // Fails only when the provider is gone.
                    let _ = generations.wait_for(|now| *now != generation).await;
                };
                // The change is looked at first each time this is polled, so
                // no request starts after one, and one under way is dropped.
                let catalog = tokio::select! {
                    biased;
                    () = outdated => continue,
                    catalog = self.read_with(provider, plan) => catalog,
                };
                if self.keep(provider, catalog, generation).await {
                    break;
                }
            }
        }
        provider.lock().refreshing = false;
        self.changed();
        provider.wake.notify_one();
    }

    async fn read_with(&self, provider: &Provider, plan: ReadPlan) -> StoredCatalog {
        let key = self.key(&provider.manifest, &plan.key_place).await;
        self.remember_credential(provider, &key, plan.generation);
        // Lets a change made while the key was loaded end this read here.
        tokio::task::yield_now().await;
        let mut previous = plan.previous.clone();
        let failed = |reason: String| {
            let status = provider_error(reason);
            previous.failed(&status, status.clone());
            previous
        };
        match &self.inner.transport {
            Err(reason) => failed(reason.clone()),
            Ok(transport) => {
                let read = read_catalog(&provider.manifest, transport, &key, plan);
                match tokio::time::timeout(READ_LIMIT, read).await {
                    Ok(catalog) => catalog,
                    Err(_) => failed(format!(
                        "the read was not done after {} minutes",
                        READ_LIMIT.as_secs() / 60
                    )),
                }
            }
        }
    }

    /// Takes over what was read, unless a setting has changed since.
    async fn keep(&self, provider: &Provider, mut catalog: StoredCatalog, generation: u64) -> bool {
        {
            let mut state = provider.lock();
            if state.generation() != generation {
                return false;
            }
            state.read_generation = Some(generation);
            // A request was told to wait while this was read.
            if state.catalog.waits_until() > catalog.waits_until() {
                catalog.status = state.catalog.status.clone();
            }
            state.catalog = catalog.clone();
        }
        provider.save_catalog(catalog).await;
        true
    }
}

impl Provider {
    async fn save_catalog(&self, catalog: StoredCatalog) {
        let path = self.dir.join("catalog.json");
        let saved = blocking(move || {
            atomic_write_json(&path, &catalog, false).map_err(|error| error.to_string())
        })
        .await;
        if let Err(error) = saved {
            tracing::warn!(provider = %self.manifest.id, %error, "Remote catalog not saved");
        }
    }

    fn open(manifest: Arc<RemoteProviderManifest>, dir: PathBuf) -> Self {
        let settings = load(&dir).and_then(|mut settings| {
            // The file may have been edited by hand.
            if let Some(address) = settings.base_url.take() {
                settings.base_url = Some(owner_origin(&address).map_err(|reason| {
                    format!("this provider's saved gateway address cannot be used: {reason}")
                })?);
            }
            Ok(settings)
        });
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
                model_waits: BTreeMap::new(),
                generation: watch::channel(0).0,
                read_generation: None,
                refreshing: false,
                stopped: false,
                credential: None,
            }),
            reading: tokio::sync::Mutex::new(()),
            changing: Arc::default(),
            wake: Notify::new(),
            #[cfg(test)]
            fail_next_save: Arc::default(),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Runtime> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn save(&self, settings: &ProviderSettings) -> Result<(), String> {
        let (dir, settings) = (self.dir.clone(), settings.clone());
        blocking(move || save(&dir, &settings)).await?;
        #[cfg(test)]
        if self.fail_next_save.swap(false, Ordering::SeqCst) {
            return Err("the settings file was written and not confirmed".into());
        }
        Ok(())
    }

    /// Saves `after`. A save can fail once its file is in place, so then the
    /// settings that stay in use are written again.
    async fn save_over(
        &self,
        after: &ProviderSettings,
        in_use: &ProviderSettings,
    ) -> Result<(), String> {
        let saved = self.save(after).await;
        if saved.is_err() {
            if let Err(error) = self.save(in_use).await {
                tracing::warn!(provider = %self.manifest.id, %error, "Settings not written back");
            }
        }
        saved
    }

    /// Takes over other settings or another key, and ends a read under the
    /// old ones.
    fn use_settings(&self, settings: ProviderSettings) {
        let mut state = self.lock();
        state.settings = Ok(settings);
        state.credential = None;
        state.outdate();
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
        (state.generation(), place)
    }

    /// What a read or a request needs. `Err` when the provider is off or
    /// unusable.
    pub(super) fn plan(&self) -> Result<ReadPlan, String> {
        let (generation, place) = self.key_place();
        let key_place = place?;
        let state = self.lock();
        if state.stopped {
            return Err("Pumas is shutting down".to_string());
        }
        let settings = state.settings.as_ref().map_err(Clone::clone)?;
        if !is_on(&self.manifest, settings) {
            return Err(format!("{} is turned off", self.manifest.display_name));
        }
        if state.generation() != generation {
            return Err("the settings changed".to_string());
        }
        Ok(ReadPlan {
            generation,
            base: Url::parse(&key_place.origin).map_err(|error| error.to_string())?,
            key_place,
            previous: state.catalog.clone(),
        })
    }

    /// When this provider is to be read next. `None` while it is off, and
    /// during a shutdown.
    fn due(&self) -> Option<DateTime<Utc>> {
        let state = self.lock();
        let settings = state.settings.as_ref().ok()?;
        if state.stopped || !is_on(&self.manifest, settings) {
            return None;
        }
        let catalog = &state.catalog;
        let Some(last) = catalog.last_read_at.as_deref().and_then(parsed) else {
            return Some(DateTime::<Utc>::MIN_UTC);
        };
        let interval = Duration::from_secs(self.interval(settings));
        let after = |wait: Duration| {
            chrono::Duration::from_std(wait)
                .ok()
                .and_then(|wait| last.checked_add_signed(wait))
                .unwrap_or(DateTime::<Utc>::MAX_UTC)
        };
        let mut at = match catalog.failures {
            0 => after(interval),
            failures => {
                let retry = after(FIRST_RETRY.saturating_mul(1u32 << (failures - 1).min(20)));
                // A retry for the prices alone would find their site waiting.
                let retry = catalog
                    .prices_wait_until()
                    .filter(|_| catalog.only_prices_failed)
                    .map_or(retry, |until| retry.max(until));
                retry.min(after(interval))
            }
        };
        if let Some(until) = catalog.waits_until() {
            at = at.max(until);
        }
        Some(at)
    }

    fn interval(&self, settings: &ProviderSettings) -> u64 {
        settings
            .refresh_interval_seconds
            .unwrap_or(self.manifest.remote.catalog.refresh_interval_seconds)
            .max(MIN_REFRESH_INTERVAL_SECONDS)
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
        let unknown = |reason: &str| ProviderStatus {
            state: ProviderState::Unknown,
            reason: Some(reason.to_string()),
            retry_at: None,
            observed_at: now_text(),
        };
        match &state.catalog.status {
            None => unknown("not read yet"),
            Some(status)
                if status.state == ProviderState::RateLimited
                    && status
                        .retry_at
                        .as_deref()
                        .and_then(parsed)
                        .is_some_and(|retry| retry <= Utc::now()) =>
            {
                unknown("the time the provider asked to wait is over")
            }
            Some(status) => status.clone(),
        }
    }

    /// Forgets the waits of models that are over. Whether there were any, and
    /// when the next one ends.
    fn end_model_waits(&self, now: DateTime<Utc>) -> (bool, Option<DateTime<Utc>>) {
        let mut state = self.lock();
        let before = state.model_waits.len();
        state.model_waits.retain(|_, wait| wait.until > now);
        let next = state.model_waits.values().map(|wait| wait.until).min();
        (state.model_waits.len() < before, next)
    }

    /// What holds for one model, when `status` is its provider's.
    fn status_for(status: &ProviderStatus, wait: Option<&ModelWait>) -> ProviderStatus {
        let now = Utc::now();
        let Some(wait) = wait.filter(|wait| {
            wait.until > now
                // Waiting does not help without a key.
                && status.state != ProviderState::MissingCredential
                && still_ahead(status.retry_at.as_deref()).is_none_or(|until| until < wait.until)
        }) else {
            return status.clone();
        };
        ProviderStatus {
            state: ProviderState::RateLimited,
            reason: Some(wait.reason.clone()),
            retry_at: Some(retry_text(wait.until)),
            observed_at: status.observed_at.clone(),
        }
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
            free: model.charges_unasked.is_none()
                && pricing
                    .as_ref()
                    .is_some_and(|pricing| pricing.charges_nothing(Utc::now())),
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
                status: Self::status_for(&status, state.model_waits.get(&model.provider_model_id)),
                provider_retry_at: status.retry_at.clone(),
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
            currency: remote.currency.clone(),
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
pub(super) fn is_on(manifest: &RemoteProviderManifest, settings: &ProviderSettings) -> bool {
    settings.enabled
        && settings
            .notice
            .as_ref()
            .is_some_and(|notice| notice.version == notice_version(manifest))
}

pub(super) fn base_url<'a>(
    manifest: &'a RemoteProviderManifest,
    settings: &'a ProviderSettings,
) -> &'a str {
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
    if let Some((with, version)) = &change.accept_sharing_notice {
        super::sharing::accept(manifest, settings, with, version)?;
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
    // The text can hold a key, typed into the wrong field, so it is not
    // repeated.
    let refused = || {
        "this is not a server address such as https://gateway.example.org, without a user name, \
         path or query"
            .to_string()
    };
    let url = Url::parse(text.trim()).map_err(|_| refused())?;
    let bare = url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none();
    if !bare || !url.has_host() || !matches!(url.scheme(), "http" | "https") {
        return Err(refused());
    }
    if url.scheme() == "http" && !is_here(&url) {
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

/// Runs a file operation or a long computation off the async threads.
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
            .map(retry_text),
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
pub(super) fn api_headers(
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
pub(super) fn api_url(base: &Url, path: &str) -> Result<Url, String> {
    let url = base.join(path).map_err(|error| error.to_string())?;
    if url.origin() != base.origin() {
        return Err(format!("{path:?} is not a path of {base}"));
    }
    Ok(url)
}

async fn read_catalog(
    manifest: &Arc<RemoteProviderManifest>,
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
        next.outdate_prices("the model list was not read: there is no API key");
        next.status = Some(status.clone());
        next.failures = 0;
        next.last_read_at = Some(now_text());
        return next;
    }
    let sent = secret.filter(|_| list_needs_key);
    let prices_wait_until = next.prices_wait_until();
    let read = async {
        let (entries, left_out) = read_list(manifest, transport, &plan.base, sent).await?;
        let observed_at = now_text();
        let last = next.models.clone();
        let page = match (&manifest.remote.pricing, prices_wait_until) {
            (PricingSource::PriceList(_), Some(until)) => Some(Err(Unfetched {
                reason: format!(
                    "its site asked not to be contacted before {}",
                    shown_time(until)
                ),
                retry_at: Some(until),
            })),
            (PricingSource::PriceList(list), None) => Some(fetch_price_list(transport, list).await),
            _ => None,
        };
        let unfetched = match &page {
            Some(Err(failure)) => Some(failure.retry_at),
            _ => None,
        };
        let page = page.map(|page| page.map_err(|failure| failure.reason));
        let priced = price(manifest, &plan.base, page, entries, last, &observed_at)
            .await
            .map_err(provider_error)?;
        Ok::<_, ProviderStatus>((priced, unfetched, left_out, observed_at))
    };
    let unfetched_prices;
    let status = match read.await {
        Ok(((models, pricing_failure), unfetched, left_out, observed_at)) => {
            unfetched_prices = unfetched.is_some();
            next.pricing_retry_at = unfetched.flatten().map(time_text);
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
            let shown = missing.unwrap_or_else(|| status.clone());
            next.failed(&status, shown);
            return next;
        }
    };
    let refused = matches!(
        status.state,
        ProviderState::ProviderError | ProviderState::RateLimited
    );
    // A page that was fetched and not understood is not soon another.
    next.only_prices_failed = unfetched_prices && !refused;
    next.failures = if refused || unfetched_prices {
        next.failures.saturating_add(1)
    } else {
        0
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

/// One page of a model list.
#[derive(Default)]
struct ListPage {
    entries: Vec<(RemoteModel, Value)>,
    left_out: Vec<String>,
    /// Asks for the next page.
    cursor: Option<String>,
}

/// `Err` when the page is in no form Pumas knows.
fn read_page(manifest: &RemoteProviderManifest, body: &[u8]) -> Result<ListPage, String> {
    let catalog = &manifest.remote.catalog;
    let unknown = || "the model list is not in a form Pumas knows".to_string();
    let body: Value = serde_json::from_slice(body).map_err(|_| unknown())?;
    let entries = match body.pointer(&catalog.entries) {
        Some(Value::Array(entries)) => entries,
        // Go services write an empty list as null.
        Some(Value::Null) => &Vec::new(),
        _ => return Err(unknown()),
    };
    let mut page = ListPage::default();
    for entry in entries {
        match read_entry(&manifest.id, &catalog.fields, entry) {
            Ok(model) => page.entries.push((model, entry.clone())),
            Err(reason) => page.left_out.push(reason),
        }
    }
    page.cursor = catalog.pagination.as_ref().and_then(|pagination| {
        let more = pagination
            .more
            .as_ref()
            .is_none_or(|more| body.pointer(more).and_then(Value::as_bool) == Some(true));
        body.pointer(&pagination.cursor)
            .and_then(Value::as_str)
            .filter(|cursor| more && !cursor.is_empty())
            .map(str::to_string)
    });
    Ok(page)
}

/// Every page of the list, or nothing. The text says which entries were left
/// out.
async fn read_list(
    manifest: &Arc<RemoteProviderManifest>,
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
    let mut size = 0;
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
        size += reply.body.len();
        if size > MAX_BODY {
            return Err(provider_error(format!(
                "the model list is larger than {} MiB",
                MAX_BODY / 1024 / 1024
            )));
        }
        let reads = manifest.clone();
        let read = blocking(move || read_page(&reads, &reply.body))
            .await
            .map_err(provider_error)?;
        left_out.extend(read.left_out);
        for (model, entry) in read.entries {
            if seen.insert(model.id.clone()) {
                found.push((model, entry));
            } else {
                left_out.push(format!("{:?} is listed twice", model.provider_model_id));
            }
        }
        let Some(next) = read.cursor else { break };
        if !cursors.insert(next.clone()) {
            return Err(provider_error(
                "the model list repeats a page, so it never ends".to_string(),
            ));
        }
        cursor = Some(next);
    }
    let left_out = left_out.first().map(|first| {
        format!(
            "{} of the list's entries were left out: {}",
            left_out.len(),
            clipped(first)
        )
    });
    Ok((found, left_out))
}

type Priced = (Vec<RemoteModel>, Option<ReadFailure>);

/// Each entry with its price. A price that cannot be read now keeps the last
/// one, with why. `Err` only when reading itself broke off.
async fn price(
    manifest: &Arc<RemoteProviderManifest>,
    base: &Url,
    page: Option<Result<String, String>>,
    entries: Vec<(RemoteModel, Value)>,
    previous: Vec<RemoteModel>,
    observed_at: &str,
) -> Result<Priced, String> {
    let source_url = match &manifest.remote.pricing {
        PricingSource::Free(free) => free.terms_url.clone(),
        PricingSource::Catalog(_) => api_url(base, &manifest.remote.catalog.path)?.to_string(),
        PricingSource::PriceList(list) => list.url.clone(),
    };
    let (manifest, observed_at) = (manifest.clone(), observed_at.to_string());
    // A page can be long and is not trusted, so it is not read on a thread
    // that answers requests.
    blocking(move || {
        Ok(priced(
            &manifest,
            &source_url,
            page,
            entries,
            &previous,
            &observed_at,
        ))
    })
    .await
}

/// The part of [`price`] that contacts nobody.
fn priced(
    manifest: &RemoteProviderManifest,
    source_url: &str,
    page: Option<Result<String, String>>,
    entries: Vec<(RemoteModel, Value)>,
    previous: &[RemoteModel],
    observed_at: &str,
) -> Priced {
    let pricing = |source: PriceOrigin,
                   prices: Vec<Price>,
                   unread: Unread,
                   missing: &BTreeMap<Slot, Missing>| ModelPricing {
        source,
        source_url: Some(source_url.to_string()),
        currency: manifest.remote.currency.clone(),
        observed_at: observed_at.to_string(),
        unread_prices: unread.prices(missing, &prices),
        prices,
        unread: unread.notes,
        stale_reason: None,
    };
    let mut failure: Option<String> = None;
    let mut missing: BTreeMap<Slot, Missing> = BTreeMap::new();
    // Each with why the model is charged for work no request asks for, if it
    // is.
    type Reading = (PriceReading, Option<String>);
    let (origin, readings): (PriceOrigin, Vec<Reading>) = match &manifest.remote.pricing {
        PricingSource::Free(_) => {
            let models = entries
                .into_iter()
                .map(|(model, _)| RemoteModel {
                    pricing: Some(pricing(
                        PriceOrigin::Free,
                        Vec::new(),
                        Unread::default(),
                        &BTreeMap::new(),
                    )),
                    ..model
                })
                .collect();
            return (models, None);
        }
        PricingSource::Catalog(map) => (
            PriceOrigin::Catalog,
            entries
                .iter()
                .map(|(_, entry)| (read_prices(entry, map), charges_unasked(entry, map)))
                .collect(),
        ),
        PricingSource::PriceList(list) => {
            let page = page.unwrap_or_else(|| Err("it was not fetched".to_string()));
            let readings = match page.and_then(|text| read_price_list(&text, list)) {
                Err(reason) => {
                    let reason = clipped(&format!("the price list could not be read: {reason}"));
                    failure = Some(reason.clone());
                    vec![(PriceReading::Unreadable(reason), None); entries.len()]
                }
                Ok(reading) => {
                    failure = (!reading.problems.is_empty()).then(|| reading.problems.join("; "));
                    let readings = join_rows(&reading, list, &entries);
                    missing = reading.missing;
                    readings
                }
            };
            (PriceOrigin::PriceList, readings)
        }
    };
    let today = Utc::now().date_naive();
    let last: HashMap<&str, &RemoteModel> = previous
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    let models = entries
        .into_iter()
        .zip(readings)
        .map(|((mut model, _), (reading, unasked))| {
            let last = last.get(model.id.as_str()).copied();
            // What it was charged for still holds while not all was read again,
            // also for a version of it that is new.
            let unreadable = matches!(reading, PriceReading::Unreadable(_));
            let kept = last.filter(|_| unreadable || !missing.is_empty());
            let id = &model.provider_model_id;
            model.charges_unasked = unasked
                .or_else(|| kept.and_then(|last| last.charges_unasked.clone()))
                .or_else(|| {
                    (previous.iter().filter(|_| unreadable))
                        .filter(|other| price_list::is_version(id, &other.provider_model_id))
                        .find_map(|other| other.charges_unasked.clone())
                });
            let last = last.and_then(|last| last.pricing.as_ref());
            (model.pricing, model.pricing_reason) = match (reading, last) {
                (PriceReading::None(reason), _) | (PriceReading::Unreadable(reason), None) => {
                    (None, Some(reason))
                }
                (PriceReading::Unreadable(reason), Some(last)) => (Some(stale(last, reason)), None),
                (PriceReading::Prices { prices, unread }, last) => {
                    let prices = match last {
                        Some(last) => with_unreadable(prices, last, &unread, &missing, today),
                        None => prices,
                    };
                    (Some(pricing(origin, prices, unread, &missing)), None)
                }
            };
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

/// Why a price list was not fetched, and when its site says to ask again.
struct Unfetched {
    reason: String,
    retry_at: Option<DateTime<Utc>>,
}

/// The page, fetched without the key or any header of the provider's API.
async fn fetch_price_list(
    transport: &Transport,
    list: &PriceListSource,
) -> Result<String, Unfetched> {
    let failed = |reason| Unfetched {
        reason,
        retry_at: None,
    };
    let url = Url::parse(&list.url).map_err(|error| failed(error.to_string()))?;
    let host = url.host_str().unwrap_or_default().to_string();
    let reply = transport.get(url, HeaderMap::new()).await.map_err(failed)?;
    if !reply.is_success() {
        return Err(Unfetched {
            reason: format!("{host} answered HTTP {}", reply.status),
            retry_at: reply.retry_at,
        });
    }
    Ok(reply.text())
}

fn read_price_list(text: &str, list: &PriceListSource) -> Result<PriceListReading, String> {
    let reading = match &list.rows {
        Some(rows) => price_list::read_rows(text, list.format, rows),
        None => gemini::read_price_list(text, list.format),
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
) -> Vec<(PriceReading, Option<String>)> {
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
        .zip(&keys)
        .map(|(row, (id, _))| {
            let row = match row {
                Err(reason) => {
                    let unasked = price_list::unasked_by_version(reading, id);
                    return (PriceReading::Unreadable(reason), unasked);
                }
                Ok(row) => row,
            };
            let PricedRow { prices, unread, .. } = row;
            let reading = if !prices.is_empty() {
                PriceReading::Prices {
                    prices: prices.clone(),
                    unread: unread.clone(),
                }
            } else if unread.is_empty() {
                PriceReading::None("the price list states no price for it".to_string())
            } else {
                PriceReading::Unreadable(unread.notes.join("; "))
            };
            (reading, row.unasked.clone())
        })
        .collect()
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
