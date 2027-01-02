//! The remote provider manifest kind (ADR 0018 section 3).
//!
//! A remote provider runs models at a cloud service, such as OpenAI or
//! OpenRouter. Its manifest says where the provider's API, model list and
//! prices are and how to read them. It never holds a model name, a model
//! fact or a price: those are read from the provider at run time
//! (`crate::remote_providers`).
//!
//! # Rules
//!
//! - Unknown fields are rejected at every level.
//! - `remote.baseUrl` is one https origin. The credential and the declared
//!   headers go only there; the price list is fetched without either.
//! - A provider whose model list needs no key declares an authenticated
//!   `availabilityProbe`, so a wrong key is found.
//! - Attribution and identity headers are refused.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::connector::{is_https_url, is_one_line_text, ConnectorPresentation};
use super::manifest::{
    adapter_endpoint_violations, identity_violations, is_app_id, is_request_path,
    presentation_mark_violations, AdapterTier, GatewayEndpointKey, Identity, Maintainer,
    PluginKind,
};
use crate::access::OperationName;
use crate::model_library::ModelType;
use crate::providers::ServingTask;

/// A remote provider's manifest, schema version 1.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemoteProviderManifest {
    pub manifest_version: u32,
    /// Always [`PluginKind::RemoteProvider`].
    pub kind: PluginKind,
    /// App id (`[a-z][a-z0-9-]*`) and the prefix of every model id of this
    /// provider (`openrouter:<provider's model id>`).
    pub id: String,
    pub display_name: String,
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    pub maintainer: Maintainer,
    #[serde(default)]
    pub presentation: Option<ConnectorPresentation>,
    pub remote: Remote,
    pub adapter: RemoteAdapter,
    #[serde(default)]
    pub pipeline: RemotePipeline,
}

/// The `remote` section.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Remote {
    /// The API's https origin. The credential is sent nowhere else.
    pub base_url: String,
    /// Whether the owner may name another origin of the same service (a
    /// Community Tokens gateway). `baseUrl` is then the default.
    #[serde(default)]
    pub base_url_override: bool,
    /// The network whose members' computers run the models, by its id in the
    /// connector manifest that shares models with it. A request to such a
    /// model must not come from a connector: it could go round for ever.
    #[serde(default)]
    pub shared_network: Option<String>,
    /// The provider's page where the owner makes a key.
    #[serde(default)]
    pub keys_url: Option<String>,
    /// The provider's terms, linked from the notice.
    pub terms: String,
    /// The provider's privacy policy, linked from the notice.
    pub privacy_policy: String,
    /// What the notice says about this provider beyond the common text, one
    /// line each.
    #[serde(default)]
    pub notice: Vec<String>,
    pub credential: RemoteCredential,
    /// Fixed headers sent with every API request (`anthropic-version`).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub catalog: CatalogSource,
    /// An authenticated read that shows whether the key works, for a
    /// provider whose model list needs none. Only its status is read.
    #[serde(default)]
    pub availability_probe: Option<AvailabilityProbe>,
    pub pricing: PricingSource,
    /// What prices and reported costs are in (`USD`).
    pub currency: String,
    /// The provider's request fields that limit data handling, as owner
    /// settings.
    #[serde(default)]
    pub data_controls: Vec<DataControl>,
    /// A request field that makes the provider refuse a request whose prices
    /// are above given ones.
    #[serde(default)]
    pub price_cap: Option<PriceCap>,
}

/// Where the prices a reservation used are written in a request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceCap {
    /// JSON pointer to the object that holds them.
    pub field: String,
    pub units: Vec<PriceCapUnit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceCapUnit {
    /// The key in that object.
    pub field: String,
    pub unit: PriceUnit,
    /// How many of the unit the price is for: a power of ten.
    pub per: u64,
}

/// How the provider takes its key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemoteCredential {
    /// The header that carries the key (`Authorization`, `x-api-key`).
    pub header: String,
    /// The word before the key (`Bearer`), when the header takes one.
    #[serde(default)]
    pub scheme: Option<String>,
    /// An environment variable read when no key is saved. Never written.
    #[serde(default)]
    pub env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct AvailabilityProbe {
    pub path: String,
}

/// Whether a read needs the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CredentialUse {
    Required,
    /// The provider publishes it; the key is not sent.
    None,
}

/// Where the provider's model list is and how to read it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CatalogSource {
    pub path: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    pub credential: CredentialUse,
    /// JSON pointer to the array of entries.
    pub entries: String,
    #[serde(default)]
    pub pagination: Option<Pagination>,
    /// How often the provider's list is worth reading again. The owner may
    /// change it.
    pub refresh_interval_seconds: u64,
    pub fields: CatalogFields,
}

/// A cursor-paginated list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Pagination {
    /// The query parameter that takes the cursor.
    pub parameter: String,
    /// JSON pointer to the next cursor in a page. Absent or null ends the
    /// list.
    pub cursor: String,
    /// JSON pointer to a boolean that must be true for another page.
    #[serde(default)]
    pub more: Option<String>,
}

/// JSON pointers from an entry to the facts Pumas reads. A fact with no
/// pointer is absent, and the entry says which.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CatalogFields {
    pub id: IdField,
    #[serde(default)]
    pub name: Option<String>,
    /// A Unix time or an RFC 3339 time.
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub context_length: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<String>,
    #[serde(default)]
    pub input_modalities: Option<ModalityField>,
    #[serde(default)]
    pub output_modalities: Option<ModalityField>,
    /// Values that name a use `output_modalities` alone cannot tell apart
    /// (a reranker and a decision model both answer `json`).
    #[serde(default)]
    pub category: Option<CategoryField>,
    /// For a list that names the work a model does and not the data it takes:
    /// its names, and the operation each one is.
    #[serde(default)]
    pub capabilities: Option<CapabilityField>,
    /// `active`, `deprecated` or `retired`.
    #[serde(default)]
    pub lifecycle: Option<String>,
    /// The date the provider stops serving the model.
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub model_family: Option<String>,
    #[serde(default)]
    pub weights_repo: Option<String>,
    /// What a rolling alias points at now.
    #[serde(default)]
    pub alias_target: Option<String>,
    #[serde(default)]
    pub thinking: Option<ThinkingField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct IdField {
    pub pointer: String,
    /// A resource prefix that is no part of the id (Gemini's `models/`).
    #[serde(default)]
    pub strip_prefix: Option<String>,
}

/// A kind of data, by the names of ADR 0005's primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemoteModality {
    Text,
    Image,
    Audio,
    Video,
    Json,
    Vector,
}

/// How a model list states modalities: a list of names, flags, or both.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ModalityField {
    /// JSON pointer to an array of names.
    #[serde(default)]
    pub list: Option<String>,
    /// The provider's names and the primitives they mean.
    #[serde(default)]
    pub map: BTreeMap<String, RemoteModality>,
    /// Names in `list` that are no modality (`tools`). Any other unmapped
    /// name is recorded on the entry.
    #[serde(default)]
    pub not_modalities: Vec<String>,
    /// JSON pointers to booleans, and the primitive each declares.
    #[serde(default)]
    pub flags: BTreeMap<String, RemoteModality>,
    /// What the API family itself defines for every model (the Messages API
    /// takes and answers text). Never a claim about one model.
    #[serde(default)]
    pub protocol: Vec<RemoteModality>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CategoryField {
    pub list: String,
    /// The provider's names and the library category each one is.
    pub map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CapabilityField {
    pub list: String,
    /// The provider's names and the operation each one is, by the names of
    /// `/v1/model-operations`.
    pub map: BTreeMap<String, OperationName>,
}

/// How a model list says whether a model can answer without thinking first.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ThinkingField {
    /// JSON pointer to an array of the settings the model takes.
    pub list: String,
    /// The name there of the setting for thinking.
    pub value: String,
    /// JSON pointer to a boolean: `true` when the model always thinks, and
    /// refuses a request that turns it off. Without one there, nobody knows.
    pub always: String,
}

/// An owner setting the provider takes as a request field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct DataControl {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub help: Option<String>,
    /// JSON pointer to the request field the chosen value is written to.
    pub field: String,
    pub options: Vec<DataControlOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct DataControlOption {
    pub id: String,
    pub label: String,
    pub value: serde_json::Value,
}

/// What a price is charged for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PriceUnit {
    InputToken,
    CachedInputToken,
    CacheWriteToken,
    /// One token kept in a cache for one hour.
    CacheStorageTokenHour,
    OutputToken,
    ReasoningToken,
    InputImage,
    OutputImage,
    WebSearch,
    Request,
}

impl PriceUnit {
    /// Token units are quoted per million tokens; the rest per one.
    pub fn is_token(self) -> bool {
        matches!(
            self,
            Self::InputToken
                | Self::CachedInputToken
                | Self::CacheWriteToken
                | Self::CacheStorageTokenHour
                | Self::OutputToken
                | Self::ReasoningToken
        )
    }
}

/// Where prices come from.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PricingSource {
    /// Fields of the model list.
    Catalog(CatalogPricing),
    /// The provider's published price list.
    PriceList(PriceListSource),
    /// The provider charges no money for any model, and says so on a page.
    /// A statement about the provider, never a price value.
    Free(FreePricing),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct FreePricing {
    /// The page where the provider says it charges nothing.
    pub terms_url: String,
}

/// Prices in the model list, as amounts per single unit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CatalogPricing {
    /// JSON pointer to an entry's price object.
    pub object: String,
    pub units: Vec<CatalogPriceField>,
    /// Values that mean "decided per request" (`-1`).
    #[serde(default)]
    pub dynamic: Vec<String>,
    /// Price fields whose unit the provider does not state clearly, and why.
    /// They are left unread, with that reason, and never guessed.
    #[serde(default)]
    pub unclear: BTreeMap<String, String>,
    /// Fields that can only make a request cheaper, with what they are. They
    /// are shown, and the prices above stay the most it can cost.
    #[serde(default)]
    pub reductions: BTreeMap<String, String>,
    /// Entries whose prices, or some of them, are not in the units above.
    #[serde(default)]
    pub exceptions: Vec<PriceException>,
    /// Which entries are charged for work no request asks for.
    #[serde(default)]
    pub unasked: Vec<UnaskedCharge>,
    /// Prices that replace the base ones under a condition.
    #[serde(default)]
    pub overrides: Option<PriceOverrides>,
}

/// Entries that state prices in another unit than the provider's others, such
/// as speech models priced per character. What it covers is left unread, with
/// the reason, and never guessed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceException {
    /// JSON pointer to a list in the entry.
    pub list: String,
    /// Applies to entries whose list holds this value.
    pub value: String,
    /// The price fields it covers. Empty: the entry has no readable price.
    #[serde(default)]
    pub fields: Vec<String>,
    pub reason: String,
}

/// Entries that do paid work by themselves, such as a web search before every
/// answer: those that have the price `field` and whose `list` holds `value`.
/// No request bounds how much of it they do.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct UnaskedCharge {
    /// One of the price fields that `units` names. An entry without it, or
    /// with a price of zero, is not meant.
    pub field: String,
    /// JSON pointer to a list in the entry.
    pub list: String,
    pub value: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CatalogPriceField {
    pub field: String,
    pub unit: PriceUnit,
    #[serde(default)]
    pub condition: Option<ConditionRule>,
}

/// The keys of a price object's conditional entries.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceOverrides {
    pub field: String,
    /// Applies to prompts longer than this.
    pub min_prompt_tokens: String,
    /// `HHMM` clock numbers, start inclusive and end exclusive.
    pub utc_start: String,
    pub utc_end: String,
    pub utc_days: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DocumentFormat {
    /// Markdown, with pipe tables and embedded HTML tables.
    Markdown,
    Html,
}

/// A published price list and how to read it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceListSource {
    pub url: String,
    pub format: DocumentFormat,
    /// How a table row joins a model. Absent when the family adapter reads
    /// the document (`adapter.custom.parts` names `price_list`).
    #[serde(default)]
    pub rows: Option<PriceRows>,
}

/// A price list whose table rows are models.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceRows {
    /// The number of tokens a token price is for, as the page states it.
    pub per_tokens: u64,
    /// Text the page must hold that states that scale. Needed when the cells
    /// do not state it themselves: without it no price is read, so a page
    /// that changes its scale is never misread.
    #[serde(default)]
    pub scale_text: Option<String>,
    pub join: RowJoin,
    pub cells: PriceCells,
    /// Text in parentheses after a row's name, and what it means. A row with
    /// any other gives no price, with that reason.
    #[serde(default)]
    pub qualifiers: Vec<RowQualifier>,
    /// Sentences that state a prompt length, by id, with `{tokens}` where
    /// the number is.
    #[serde(default)]
    pub thresholds: BTreeMap<String, String>,
    pub tables: Vec<PriceTable>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RowJoin {
    pub field: JoinField,
    /// Try the id without its `:tag` when no row has the exact id.
    #[serde(default)]
    pub without_tag: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum JoinField {
    Id,
    Name,
}

/// What price cells look like, apart from `$<amount>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceCells {
    /// Text allowed after an amount (`/ MTok`). Empty: an amount stands
    /// alone.
    #[serde(default)]
    pub suffixes: Vec<String>,
    /// Cells that state no price (`-`). An empty cell always does.
    #[serde(default)]
    pub none: Vec<String>,
    /// Cells that state a price of zero (`Free`).
    #[serde(default)]
    pub free: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RowQualifier {
    /// The text, with `{tokens}` where a prompt length is.
    pub text: String,
    /// Whether more text may follow it.
    #[serde(default)]
    pub prefix: bool,
    /// It describes the model, not its price.
    #[serde(default)]
    pub note: bool,
    /// `{tokens}` is the longest prompt the row is for.
    #[serde(default)]
    pub prompt_up_to: bool,
    /// The row is for prompts longer than `{tokens}`.
    #[serde(default)]
    pub prompt_over: bool,
    #[serde(default)]
    pub condition: Option<ConditionRule>,
}

/// One table, found by what precedes it. Every selector given must match.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceTable {
    /// The nearest heading's text.
    #[serde(default)]
    pub heading: Option<String>,
    /// The nearest named anchor (`<a id="...">`).
    #[serde(default)]
    pub anchor: Option<String>,
    /// The nearest line of plain text that stands alone (`Standard`). A
    /// table with such a line after its heading or anchor is matched only by
    /// a manifest that names it, so an unknown tier is not read as the
    /// standard price.
    #[serde(default)]
    pub label: Option<String>,
    pub model_column: String,
    #[serde(default)]
    pub modality_column: Option<ModalityColumn>,
    pub columns: Vec<PriceColumn>,
    /// Columns that are not read as prices. An amount in one is recorded as
    /// unread.
    #[serde(default)]
    pub ignore_columns: Vec<String>,
    /// Which rows are models that are charged for work no request asks for.
    #[serde(default)]
    pub unasked: Vec<UnaskedRow>,
    /// What every price of the table depends on (a batch tier).
    #[serde(default)]
    pub condition: Option<ConditionRule>,
}

/// Rows of models that do paid work by themselves, as [`UnaskedCharge`]: those
/// whose cell in `column` has the word `value`, in any case.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct UnaskedRow {
    /// One of the table's `ignoreColumns`.
    pub column: String,
    pub value: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ModalityColumn {
    pub header: String,
    pub map: BTreeMap<String, RemoteModality>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PriceColumn {
    pub header: String,
    pub unit: PriceUnit,
    #[serde(default)]
    pub condition: Option<ConditionRule>,
}

/// What a price depends on, in the source's own words, with the parts Pumas
/// can compare typed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConditionRule {
    /// The source's wording.
    pub description: String,
    /// The provider's service tier or mode.
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub modalities: Vec<RemoteModality>,
    #[serde(default)]
    pub cache_ttl_seconds: Option<u64>,
    /// A threshold id: for prompts up to it.
    #[serde(default)]
    pub prompt_up_to: Option<String>,
    /// A threshold id: for prompts over it.
    #[serde(default)]
    pub prompt_over: Option<String>,
    /// How the page's sentence that explains the condition begins. The
    /// sentence is added to the description.
    #[serde(default)]
    pub stated_in: Option<String>,
}

/// The API family a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemoteFamily {
    OpenaiCompatible,
    AnthropicMessages,
    Gemini,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemoteAdapter {
    /// `openai_compatible` or `custom`; `pumas_protocol` needs a worker
    /// Pumas launches.
    pub tier: AdapterTier,
    pub family: RemoteFamily,
    pub tasks: Vec<ServingTask>,
    /// Gateway endpoints and the provider's path for each. A family with its
    /// own API declares none.
    #[serde(default)]
    pub endpoints: BTreeMap<GatewayEndpointKey, String>,
    #[serde(default)]
    pub custom: Option<RemoteCustomAdapter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemoteCustomAdapter {
    /// The family adapter module, keyed in code.
    pub id: String,
    #[serde(default)]
    pub parts: Vec<RemoteAdapterPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemoteAdapterPart {
    /// The module reads the price list, which a table mapping cannot express.
    PriceList,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemotePipeline {
    /// What the provider's statuses mean for a read of its model list or a
    /// check of the key. The first match wins; a status no rule names is a
    /// provider error that states the status. They hold for a model request
    /// too, unless `requestErrors` says otherwise.
    #[serde(default)]
    pub errors: Vec<ErrorRule>,
    /// What a status means for one request to a model, where that is not
    /// what it means for the provider (a refused prompt). The first match
    /// wins, and comes before `errors`.
    #[serde(default)]
    pub request_errors: Vec<RequestErrorRule>,
    /// How a 429 shows that it is about one model, so that the others can go
    /// on. Without it, a wait holds for all of the provider's models.
    #[serde(default)]
    pub model_limit: Option<ModelLimit>,
    #[serde(default)]
    pub usage: RemoteUsageFields,
    /// Where the provider's own id of a request is. The header counts first.
    #[serde(default)]
    pub request_id: RequestIdField,
    /// How this provider's requests differ from its family's, by endpoint.
    #[serde(default)]
    pub request: BTreeMap<GatewayEndpointKey, RequestRules>,
}

/// What the body of a 429 says about whose limit was reached. Only what the
/// provider documents belongs here: a limit of the account that is taken for a
/// model's would go on being passed by the other models.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ModelLimit {
    /// JSON pointer to the name of the limit.
    pub source: String,
    /// The names of limits that count each model by itself. Any other is for
    /// the whole provider.
    pub of_model: BTreeSet<String>,
    /// JSON pointer to what is there only when a company that runs the model
    /// refused, and not the provider itself. It counts when no limit is named.
    #[serde(default)]
    pub upstream: Option<String>,
}

/// What the provider reports about a request beyond its family's usage.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RemoteUsageFields {
    /// JSON pointer, in the answer's `usage`, to what the request cost in
    /// `remote.currency`.
    #[serde(default)]
    pub cost: Option<String>,
    /// What a request that ran on the owner's own account with the model's
    /// host cost there, which `cost` leaves out.
    #[serde(default)]
    pub own_account: Option<OwnAccountCost>,
}

/// JSON pointers in the answer's `usage`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OwnAccountCost {
    /// `true` there says that the request ran on such an account.
    pub flag: String,
    pub cost: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RequestIdField {
    #[serde(default)]
    pub header: Option<String>,
    /// JSON pointer in the answer, or in an event of a stream.
    #[serde(default)]
    pub pointer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RequestRules {
    /// Fields sent when the caller gives none, such as one that turns off what
    /// the owner's account adds to each request and is charged for. They must
    /// cost nothing by themselves.
    #[serde(default)]
    pub defaults: BTreeMap<String, serde_json::Value>,
    /// Fields this provider takes under another name.
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
    /// Fields this provider takes beyond its family's that cost nothing by
    /// themselves and select no other model. Any other makes the most a
    /// request can cost unknown.
    #[serde(default)]
    pub fields: BTreeSet<String>,
    /// The `fields`, with their values, that ask a model not to think. Sent
    /// only where the model list says that the model can do without.
    #[serde(default)]
    pub no_thinking: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RequestErrorRule {
    pub status: u16,
    #[serde(default)]
    pub body_contains: Option<String>,
    pub code: RequestErrorCode,
    pub reason: String,
}

/// Why a provider did not answer one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RequestErrorCode {
    /// The request is not valid for the model.
    InvalidRequest,
    MissingCredential,
    /// The provider's rules or this account do not allow it.
    ProviderFailure,
    UnknownModel,
    Retired,
    RateLimited,
    ProviderError,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ErrorRule {
    pub status: u16,
    /// Text the body must contain, for a provider that uses one status for
    /// several failures.
    #[serde(default)]
    pub body_contains: Option<String>,
    pub state: ErrorState,
    /// The reason shown. The provider's own message is never repeated: it
    /// may hold part of the key.
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorState {
    MissingCredential,
    RateLimited,
    ProviderError,
}

/// Headers Pumas never lets a manifest set: the client's own, cookies, and
/// those that name the app or the user to the provider.
const REFUSED_HEADERS: &[&str] = &[
    "authorization",
    "api-key",
    "cookie",
    "from",
    "host",
    "http-referer",
    "openai-organization",
    "openai-project",
    "origin",
    "proxy-authorization",
    "referer",
    "user-agent",
    "x-api-key",
    "x-forwarded-for",
    "x-goog-api-key",
    "x-goog-user-project",
    "x-openrouter-categories",
    "x-openrouter-title",
    "x-title",
];

/// Request fields a manifest may not set: Pumas chooses the model and the
/// kind of answer, and tells no provider who its caller is.
const REFUSED_FIELDS: &[&str] = &[
    "messages",
    "metadata",
    "model",
    "models",
    "prompt",
    "route",
    "safety_identifier",
    "stream",
    "user",
];

/// Variables that hold other secrets, which must never go to a provider.
fn is_other_secret(env: &str) -> bool {
    ["PUMAS_", "AWS_"]
        .iter()
        .any(|prefix| env.starts_with(prefix))
        || matches!(
            env,
            "HF_TOKEN"
                | "HUGGING_FACE_HUB_TOKEN"
                | "HUGGINGFACE_HUB_TOKEN"
                | "GITHUB_TOKEN"
                | "GH_TOKEN"
        )
}

/// A path that cannot name another host: `//host/x` starts with `/` and
/// still would, and the key goes where the path leads.
fn stays_on(base_url: &str, path: &str) -> bool {
    // Not even the default origin may be named: the owner may choose another.
    is_request_path(path)
        && !path[1..].starts_with(['/', '\\'])
        && url::Url::parse(base_url).is_ok_and(|base| {
            base.join(path)
                .is_ok_and(|joined| joined.origin() == base.origin())
        })
}

impl RemoteProviderManifest {
    pub(super) fn rule_violations(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        let mut fail = |reason: String| reasons.push(reason);
        identity_violations(
            Identity {
                id: &self.id,
                derives_provider_id: true,
                display_name: &self.display_name,
                description: &self.description,
                icon: self.icon.as_deref(),
                license: None,
            },
            &mut fail,
        );
        if ModelType::from_canonical(&self.id).is_some() {
            fail(format!(
                "id {:?} is a library folder name, so its model ids could be read as library ids",
                self.id
            ));
        }
        if let Some(presentation) = &self.presentation {
            presentation_mark_violations(presentation, &mut fail);
        }
        self.remote_violations(&mut fail);
        self.adapter_violations(&mut fail);
        self.pricing_violations(&mut fail);
        self.pipeline_violations(&mut fail);
        reasons
    }

    fn pipeline_violations(&self, fail: &mut impl FnMut(String)) {
        let pipeline = &self.pipeline;
        let errors = pipeline
            .errors
            .iter()
            .map(|rule| ("errors", rule.status, &rule.reason));
        let request_errors = pipeline
            .request_errors
            .iter()
            .map(|rule| ("requestErrors", rule.status, &rule.reason));
        for (field, status, reason) in errors.chain(request_errors) {
            if !(400..600).contains(&status) {
                fail(format!(
                    "pipeline.{field} status {status} is not an error status"
                ));
            }
            if !is_one_line_text(reason) {
                fail(format!(
                    "pipeline.{field} for {status} needs a one-line reason"
                ));
            }
        }
        if let Some(limit) = &pipeline.model_limit {
            let pointers = [Some(&limit.source), limit.upstream.as_ref()];
            if !pointers.into_iter().flatten().all(|text| is_pointer(text))
                || limit.of_model.is_empty()
                || limit.of_model.iter().any(String::is_empty)
            {
                fail(
                    "pipeline.modelLimit needs JSON pointers and the names of the limits that \
                     are a model's own"
                        .to_string(),
                );
            }
        }
        let own = pipeline.usage.own_account.as_ref();
        let pointers = [&pipeline.usage.cost, &pipeline.request_id.pointer];
        let mut pointers = (pointers.into_iter().flatten())
            .chain(own.into_iter().flat_map(|own| [&own.flag, &own.cost]));
        if pointers.any(|text| !is_pointer(text)) {
            fail("pipeline.usage and pipeline.requestId.pointer must be JSON pointers".into());
        }
        if let Some(header) = &pipeline.request_id.header {
            if !is_header_name(header) {
                fail(format!(
                    "pipeline.requestId.header {header:?} is not a header name"
                ));
            }
        }
        for (endpoint, rules) in &pipeline.request {
            let named = |name: &String| {
                rules.defaults.contains_key(name)
                    || rules.rename.contains_key(name)
                    || rules.rename.values().any(|to| to == name)
                    || rules.fields.contains(name)
            };
            if REFUSED_FIELDS
                .iter()
                .any(|refused| named(&(*refused).to_string()))
            {
                fail(format!(
                    "pipeline.request for {endpoint:?} may not set {}: Pumas does, or they name \
                     the user to the provider",
                    REFUSED_FIELDS.join(", ")
                ));
            }
            if !(rules.no_thinking.keys()).all(|name| rules.fields.contains(name)) {
                fail(format!(
                    "pipeline.request for {endpoint:?} may have only its own fields in noThinking"
                ));
            }
            if !rules.no_thinking.is_empty() && self.remote.catalog.fields.thinking.is_none() {
                fail(format!(
                    "pipeline.request for {endpoint:?} has noThinking, so \
                     remote.catalog.fields.thinking must say which models take it"
                ));
            }
        }
        if let Some(network) = &self.remote.shared_network {
            if !is_app_id(network) {
                fail(format!("remote.sharedNetwork {network:?} is not an id"));
            }
        }
        if let Some(cap) = &self.remote.price_cap {
            let power_of_ten = |per: u64| per > 0 && 10u64.pow(per.ilog10()) == per;
            if !is_pointer(&cap.field)
                || cap.units.is_empty()
                || !cap
                    .units
                    .iter()
                    .all(|unit| !unit.field.is_empty() && power_of_ten(unit.per))
            {
                fail(
                    "remote.priceCap needs a request field pointer, and units with a field and a \
                     power of ten"
                        .to_string(),
                );
            }
        }
    }

    fn remote_violations(&self, fail: &mut impl FnMut(String)) {
        let remote = &self.remote;
        if !is_https_origin(&remote.base_url) {
            fail(format!(
                "remote.baseUrl {:?} must be an https origin without a path",
                remote.base_url
            ));
        }
        for (field, url) in [
            ("terms", Some(&remote.terms)),
            ("privacyPolicy", Some(&remote.privacy_policy)),
            ("keysUrl", remote.keys_url.as_ref()),
        ] {
            if url.is_some_and(|url| !is_https_url(url)) {
                fail(format!("remote.{field} must be an https URL"));
            }
        }
        if remote.notice.iter().any(|line| !is_one_line_text(line)) {
            fail("each remote.notice entry must be one line of text".to_string());
        }
        let credential = &remote.credential;
        if !is_header_name(&credential.header) {
            fail(format!(
                "remote.credential.header {:?} is not a header name",
                credential.header
            ));
        }
        if credential
            .scheme
            .as_deref()
            .is_some_and(|scheme| !is_header_name(scheme))
        {
            fail("remote.credential.scheme must be one word such as \"Bearer\"".to_string());
        }
        if credential.env.as_deref().is_some_and(|env| !is_env(env)) {
            fail(
                "remote.credential.env must be an upper-case environment variable name".to_string(),
            );
        }
        if credential.env.as_deref().is_some_and(is_other_secret) {
            fail("remote.credential.env names a variable that holds another secret".to_string());
        }
        for (name, value) in &remote.headers {
            let lower = name.to_ascii_lowercase();
            if !is_header_name(name)
                || value.is_empty()
                || !value.chars().all(|ch| ch.is_ascii_graphic() || ch == ' ')
            {
                fail(format!(
                    "remote.headers entry {name:?} is not a valid header"
                ));
            }
            if REFUSED_HEADERS.contains(&lower.as_str())
                || lower == credential.header.to_ascii_lowercase()
            {
                fail(format!(
                    "remote.headers may not set {name:?}: it carries a credential, or names the \
                     app or the user to the provider"
                ));
            }
        }
        self.catalog_violations(fail);
        match &remote.availability_probe {
            Some(probe) if !stays_on(&remote.base_url, &probe.path) => {
                fail("remote.availabilityProbe.path must be a path of remote.baseUrl".to_string())
            }
            None if remote.catalog.credential == CredentialUse::None => fail(
                "remote.availabilityProbe is needed when the model list takes no key, so that a \
                 wrong key is found"
                    .to_string(),
            ),
            _ => {}
        }
        let mut ids = BTreeSet::new();
        for control in &remote.data_controls {
            if !is_setting_id(&control.id) || !ids.insert(&control.id) {
                fail(format!(
                    "remote.dataControls id {:?} is not a valid, unique id",
                    control.id
                ));
            }
            let mut options = BTreeSet::new();
            if !is_pointer(&control.field)
                || !is_one_line_text(&control.label)
                || control.options.is_empty()
                || !control.options.iter().all(|option| {
                    is_setting_id(&option.id)
                        && options.insert(&option.id)
                        && is_one_line_text(&option.label)
                })
            {
                fail(format!(
                    "remote.dataControls {:?} needs a label, a request field pointer and options \
                     with unique ids and labels",
                    control.id
                ));
            }
        }
    }

    fn catalog_violations(&self, fail: &mut impl FnMut(String)) {
        let catalog = &self.remote.catalog;
        if !stays_on(&self.remote.base_url, &catalog.path) || catalog.path.contains(['?', '#']) {
            fail(
                "remote.catalog.path must be a path of remote.baseUrl; put parameters in query"
                    .to_string(),
            );
        }
        if catalog.refresh_interval_seconds == 0 {
            fail("remote.catalog.refreshIntervalSeconds must be greater than zero".to_string());
        }
        let fields = &catalog.fields;
        let mut pointers = vec![&catalog.entries, &fields.id.pointer];
        if let Some(pagination) = &catalog.pagination {
            pointers.push(&pagination.cursor);
            pointers.extend(&pagination.more);
            if pagination.parameter.is_empty() {
                fail("remote.catalog.pagination.parameter must not be empty".to_string());
            }
        }
        pointers.extend(
            [
                &fields.name,
                &fields.created,
                &fields.context_length,
                &fields.max_output_tokens,
                &fields.lifecycle,
                &fields.expires_at,
                &fields.model_family,
                &fields.weights_repo,
                &fields.alias_target,
            ]
            .into_iter()
            .flatten(),
        );
        for field in [&fields.input_modalities, &fields.output_modalities]
            .into_iter()
            .flatten()
        {
            pointers.extend(&field.list);
            pointers.extend(field.flags.keys());
            if field.list.is_some() == field.map.is_empty() {
                fail(
                    "a modality field needs a map with its list, and a list with its map"
                        .to_string(),
                );
            }
        }
        if let Some(capabilities) = &fields.capabilities {
            pointers.push(&capabilities.list);
        }
        if let Some(category) = &fields.category {
            pointers.push(&category.list);
            for name in category.map.values() {
                if ModelType::from_canonical(name).is_none() {
                    fail(format!(
                        "remote.catalog.fields.category maps to {name:?}, which is no library \
                         category"
                    ));
                }
            }
        }
        if let Some(thinking) = &fields.thinking {
            pointers.extend([&thinking.list, &thinking.always]);
        }
        for pointer in pointers {
            if !is_pointer(pointer) {
                fail(format!(
                    "remote.catalog pointer {pointer:?} must be a JSON pointer such as \"/id\""
                ));
            }
        }
    }

    fn adapter_violations(&self, fail: &mut impl FnMut(String)) {
        let adapter = &self.adapter;
        adapter_endpoint_violations(&adapter.tasks, &adapter.endpoints, fail);
        for path in adapter.endpoints.values() {
            if !stays_on(&self.remote.base_url, path) {
                fail(format!(
                    "adapter.endpoints {path:?} must be a path of remote.baseUrl"
                ));
            }
        }
        match (adapter.tier, adapter.family) {
            (AdapterTier::PumasProtocol, _) => fail(
                "a remote provider's adapter tier is openai_compatible or custom; pumas_protocol \
                 needs a worker Pumas launches"
                    .to_string(),
            ),
            (AdapterTier::OpenAiCompatible, RemoteFamily::OpenaiCompatible) => {
                if adapter.custom.is_some() {
                    fail("an openai_compatible remote provider takes no custom adapter".into());
                }
                if adapter.endpoints.is_empty() {
                    fail("an openai_compatible remote provider must declare endpoints".into());
                }
            }
            (AdapterTier::Custom, RemoteFamily::AnthropicMessages | RemoteFamily::Gemini) => {
                match &adapter.custom {
                    None => fail("a custom adapter tier must name its custom adapter".into()),
                    Some(custom) if !is_app_id(&custom.id) => fail(format!(
                        "adapter.custom.id {:?} is not a valid id",
                        custom.id
                    )),
                    Some(_) => {}
                }
            }
            (tier, family) => fail(format!(
                "adapter tier {tier:?} and family {family:?} disagree: openai_compatible is one \
                 generic adapter, and every other family has its own"
            )),
        }
    }

    fn pricing_violations(&self, fail: &mut impl FnMut(String)) {
        let module_reads_prices = self
            .adapter
            .custom
            .as_ref()
            .is_some_and(|custom| custom.parts.contains(&RemoteAdapterPart::PriceList));
        let currency = &self.remote.currency;
        if currency.len() != 3 || !currency.chars().all(|ch| ch.is_ascii_uppercase()) {
            fail(format!(
                "remote.currency {currency:?} must be a three-letter currency code"
            ));
        }
        match &self.remote.pricing {
            PricingSource::Free(free) => {
                if !is_https_url(&free.terms_url) {
                    fail("remote.pricing.termsUrl must be an https URL".to_string());
                }
            }
            PricingSource::Catalog(prices) => {
                if !is_pointer(&prices.object) || prices.units.is_empty() {
                    fail(
                        "remote.pricing needs a pointer to the price object and at least one unit"
                            .to_string(),
                    );
                }
                for unit in &prices.units {
                    condition_violations(unit.condition.as_ref(), &BTreeMap::new(), fail);
                }
                for exception in &prices.exceptions {
                    if !is_pointer(&exception.list)
                        || exception.value.is_empty()
                        || !is_one_line_text(&exception.reason)
                        || !exception
                            .fields
                            .iter()
                            .all(|name| prices.units.iter().any(|unit| unit.field == *name))
                    {
                        fail(format!(
                            "remote.pricing.exceptions for {:?} needs a list pointer, a value, a \
                             one-line reason, and only fields that units names",
                            exception.value
                        ));
                    }
                }
                for charge in &prices.unasked {
                    if !is_pointer(&charge.list)
                        || charge.value.is_empty()
                        || !is_one_line_text(&charge.reason)
                        || !prices.units.iter().any(|unit| unit.field == charge.field)
                    {
                        fail(format!(
                            "remote.pricing.unasked for {:?} needs a field that units names, a \
                             list pointer, a value and a one-line reason",
                            charge.value
                        ));
                    }
                }
            }
            PricingSource::PriceList(list) => {
                if !is_https_url(&list.url) || list.url.contains(['#', '@']) {
                    fail(format!(
                        "remote.pricing.url {:?} must be an https URL without credentials",
                        list.url
                    ));
                }
                if list.rows.is_some() == module_reads_prices {
                    fail(
                        "a price list is read either by its rows or by the family adapter's \
                         price_list part, and by one of them"
                            .to_string(),
                    );
                }
                if let Some(rows) = &list.rows {
                    row_violations(rows, fail);
                }
            }
        }
        if module_reads_prices && !matches!(&self.remote.pricing, PricingSource::PriceList(_)) {
            fail("the price_list part needs a price_list source".to_string());
        }
    }
}

fn row_violations(rows: &PriceRows, fail: &mut impl FnMut(String)) {
    if rows.per_tokens == 0 || rows.tables.is_empty() {
        fail("remote.pricing.rows needs perTokens above zero and at least one table".to_string());
    }
    let blank = |text: &String| text.trim().is_empty();
    if rows.scale_text.as_ref().is_some_and(blank) || rows.cells.suffixes.iter().any(blank) {
        fail("remote.pricing.rows scaleText and cell suffixes must not be blank".to_string());
    }
    // `/ MTok` states a scale; `USD` does not.
    let states_scale = |suffix: &String| suffix.contains('/') || suffix.contains("per ");
    if rows.scale_text.is_none()
        && (rows.cells.suffixes.is_empty() || !rows.cells.suffixes.iter().all(states_scale))
    {
        fail(
            "remote.pricing.rows needs scaleText, or cell suffixes that state the scale"
                .to_string(),
        );
    }
    for (id, text) in &rows.thresholds {
        if text.matches("{tokens}").count() != 1 {
            fail(format!(
                "remote.pricing.rows threshold {id:?} must hold {{tokens}} once"
            ));
        }
    }
    for qualifier in &rows.qualifiers {
        let meanings = [
            qualifier.note,
            qualifier.prompt_up_to,
            qualifier.prompt_over,
            qualifier.condition.is_some(),
        ];
        let takes_tokens = qualifier.prompt_up_to || qualifier.prompt_over;
        if meanings.iter().filter(|given| **given).count() != 1
            || takes_tokens != (qualifier.text.matches("{tokens}").count() == 1)
        {
            fail(format!(
                "remote.pricing.rows qualifier {:?} must have one meaning: note, promptUpTo or \
                 promptOver (with {{tokens}}), or condition",
                qualifier.text
            ));
        }
        condition_violations(qualifier.condition.as_ref(), &rows.thresholds, fail);
    }
    for table in &rows.tables {
        if table.heading.is_none() && table.anchor.is_none() {
            fail(
                "each remote.pricing.rows table needs a heading or an anchor to find it by"
                    .to_string(),
            );
        }
        if table.columns.is_empty() {
            fail("each remote.pricing.rows table needs at least one price column".to_string());
        }
        for charge in &table.unasked {
            if !table.ignore_columns.contains(&charge.column)
                || charge.value.is_empty()
                || !charge.value.chars().all(char::is_alphanumeric)
                || !is_one_line_text(&charge.reason)
            {
                fail(format!(
                    "remote.pricing.rows unasked for {:?} needs a column of ignoreColumns, one \
                     word as its value and a one-line reason",
                    charge.value
                ));
            }
        }
        condition_violations(table.condition.as_ref(), &rows.thresholds, fail);
        for column in &table.columns {
            condition_violations(column.condition.as_ref(), &rows.thresholds, fail);
        }
    }
}

fn condition_violations(
    condition: Option<&ConditionRule>,
    thresholds: &BTreeMap<String, String>,
    fail: &mut impl FnMut(String),
) {
    let Some(condition) = condition else { return };
    if !is_one_line_text(&condition.description) {
        fail("a price condition needs a one-line description".to_string());
    }
    if condition
        .stated_in
        .as_ref()
        .is_some_and(|text| text.trim().is_empty())
    {
        fail("a price condition's statedIn must not be blank".to_string());
    }
    for id in [&condition.prompt_up_to, &condition.prompt_over]
        .into_iter()
        .flatten()
    {
        if !thresholds.contains_key(id) {
            fail(format!(
                "a price condition names the threshold {id:?}, which is not declared"
            ));
        }
    }
}

/// `https://host[:port]`, with no user, path, query or fragment.
fn is_https_origin(value: &str) -> bool {
    url::Url::parse(value)
        .is_ok_and(|url| url.scheme() == "https" && url.origin().ascii_serialization() == value)
}

fn is_header_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

fn is_env(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_uppercase())
        && value
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

fn is_setting_id(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_lowercase())
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn is_pointer(value: &str) -> bool {
    value.len() > 1 && value.starts_with('/') && !value.chars().any(char::is_control)
}

#[cfg(test)]
#[path = "remote_provider_tests.rs"]
mod tests;
