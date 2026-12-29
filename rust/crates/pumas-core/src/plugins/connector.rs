//! The connector manifest kind (ADR 0017 section 1).
//!
//! A connector is a supervised outbound process that exposes models Pumas
//! already serves to an outside network, such as Community Tokens'
//! `ct-agent`. Its manifest shares identity, `license`, `release`, `variants`
//! and `storage` with inference backends; its `connector` section replaces
//! `worker` and `adapter`. This module decodes and validates that section; it
//! runs nothing.
//!
//! # Rules
//!
//! - Unknown fields are rejected at every level.
//! - Commands are argument vectors, never shell text. A template element may
//!   hold variables from the closed set [`TemplateVariable`]; `{fd}` appears
//!   only in a secret's `deliver`.
//! - Commands name only declared secrets; `engineAuth` names a `per_launch`
//!   secret; a `keychain` secret says which command's result carries it.
//! - Boolean controls are off unless they declare `default`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use url::Url;

use super::manifest::{
    identity_violations, is_app_id, presentation_mark_violations, release_violations,
    variant_violations, Identity, License, Maintainer, PluginKind, Qualification, Release,
    StorageNames, Variant, VariantOs,
};
use crate::providers::OpenAiGatewayEndpoint;

/// A connector's manifest, schema version 1.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConnectorManifest {
    pub manifest_version: u32,
    /// Always [`PluginKind::Connector`]; the decoder selects this type from it.
    pub kind: PluginKind,
    /// App id (`[a-z][a-z0-9-]*`).
    pub id: String,
    pub display_name: String,
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    pub maintainer: Maintainer,
    pub license: License,
    pub release: Release,
    #[serde(default)]
    pub storage: Option<StorageNames>,
    pub variants: Vec<Variant>,
    /// How the desktop draws the connector.
    #[serde(default)]
    pub presentation: Option<ConnectorPresentation>,
    pub connector: Connector,
}

/// A connector's mark. Without one the desktop draws a monogram.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConnectorPresentation {
    /// An image file the desktop ships, such as `community-tokens-icon.png`.
    #[serde(default)]
    pub image: Option<String>,
    /// The same mark for a dark background, when `image` suits only a light
    /// one. Without it the desktop shows `image` on both themes.
    #[serde(default)]
    pub image_dark: Option<String>,
    /// One line crediting the mark's owner and licence, shown with it, such
    /// as "Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND
    /// 4.0". Needs an `image`.
    #[serde(default)]
    pub credit: Option<String>,
}

/// The `connector` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Connector {
    pub network: Network,
    /// The calls the connector relays, in manifest order.
    pub endpoints: Vec<ConnectorEndpoint>,
    pub secrets: Vec<ConnectorSecret>,
    pub engine_auth: EngineAuth,
    pub commands: Commands,
    #[serde(default)]
    pub controls: Controls,
    pub events: Events,
    pub results: Results,
    pub stop: Stop,
}

/// The outside network a connector joins.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Network {
    pub id: String,
    pub display_name: String,
    pub homepage: String,
    /// The network's page that issues the one-time code the `enroll`
    /// command takes as `{invite_code}`, when the network has such a page.
    #[serde(default)]
    pub enroll_url: Option<String>,
    /// What the network calls that code, such as "Enrolment code". Absent:
    /// the desktop's generic wording.
    #[serde(default)]
    pub enroll_code_label: Option<String>,
    /// Short steps, in order, from getting that code to confirming the
    /// enrolment on the network's page. Absent: no steps are shown.
    #[serde(default)]
    pub enroll_steps: Option<Vec<String>>,
    /// Codes of the network that are not the one `enroll` takes, so that one
    /// entered by mistake is recognised before anything is sent.
    #[serde(default)]
    pub other_codes: Vec<OtherCode>,
    /// What to add to the network's own words when it refuses a code.
    #[serde(default)]
    pub enroll_hints: Vec<EnrollHint>,
    /// The commands the network's page shows with the code in them. The user
    /// may enter a whole one: its code and server are read, and it is never
    /// run.
    #[serde(default)]
    pub enroll_commands: Vec<EnrollCommand>,
    /// Pages of the network's site to link to, beside its `homepage`.
    #[serde(default)]
    pub links: Vec<NetworkLink>,
    /// The gateway `{server_url}` names unless the user overrides it.
    pub default_server: String,
    /// Whether the user may name another gateway.
    #[serde(default)]
    pub server_override: bool,
    /// What the network's operator receives from this machine, shown in the
    /// sharing notice.
    pub discloses: Vec<String>,
}

/// A page that every server of the network has.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct NetworkLink {
    /// What the link is called, such as "Live network".
    pub label: String,
    /// The page's path on the server. With `{box}`, the enrolled box's name,
    /// it is a page about this computer, and there is none before enrolling.
    pub path: String,
}

impl NetworkLink {
    const BOX: &'static str = "{box}";

    /// The page on `server`, for the box enrolled there. None when the page
    /// needs a box and there is none, or the address is not http or https.
    pub fn on(&self, server: &str, box_name: Option<&str>) -> Option<String> {
        let path = match box_name {
            Some(name) => self.path.replace(Self::BOX, &urlencoding::encode(name)),
            None if self.path.contains(Self::BOX) => return None,
            None => self.path.clone(),
        };
        page(server, &path)
    }
}

impl Network {
    /// The homepage on `server`, the one this box is enrolled with. A
    /// homepage that is not on the network's default server stays.
    pub fn homepage_on(&self, server: &str) -> Option<String> {
        let homepage = Url::parse(&self.homepage).ok()?;
        let default = Url::parse(&self.default_server).ok()?;
        if homepage.origin() != default.origin() {
            return Some(self.homepage.clone());
        }
        page(server, homepage.path())
    }
}

/// `path` on `server`, which has to be an http or https address.
fn page(server: &str, path: &str) -> Option<String> {
    let server = Url::parse(server).ok()?;
    let page = server.join(path).ok()?;
    (matches!(server.scheme(), "http" | "https") && page.origin() == server.origin())
        .then(|| page.into())
}

/// What a refusal of the network may mean.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EnrollHint {
    /// The refusal, in the connector's words.
    pub message: String,
    /// What the user can do about it.
    pub hint: String,
}

/// A code that does not belong in the enrolment field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OtherCode {
    /// What every such code starts with, and no enrolment code does.
    pub prefix: String,
    /// What it is and where it goes.
    pub reason: String,
}

/// A command that ends in, or is followed by, the enrolment code.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EnrollCommand {
    /// The words before the code, programs without directory or `.exe`.
    pub before: Vec<String>,
    /// The environment variable that names the server, set before them.
    #[serde(default)]
    pub server_variable: Option<String>,
    /// The option that names the server, after them.
    #[serde(default)]
    pub server_flag: Option<String>,
}

/// A call a connector relays, from the closed set ADR 0017 names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorEndpoint {
    /// `/v1/chat/completions`
    Chat,
    /// `/v1/images/generations`
    Images,
    /// `/v1/audio/speech`
    Speech,
    /// `/v1/audio/transcriptions`
    Transcriptions,
    /// `/v1/videos`
    Videos,
}

impl ConnectorEndpoint {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Images => "images",
            Self::Speech => "speech",
            Self::Transcriptions => "transcriptions",
            Self::Videos => "videos",
        }
    }

    /// The OpenAI-style path the endpoint names.
    pub fn path(self) -> &'static str {
        match self {
            Self::Chat => "/v1/chat/completions",
            Self::Images => "/v1/images/generations",
            Self::Speech => "/v1/audio/speech",
            Self::Transcriptions => "/v1/audio/transcriptions",
            Self::Videos => "/v1/videos",
        }
    }

    /// The gateway route that would serve a shared call, or why the endpoint
    /// is not offered. An endpoint with no gateway route is never offered.
    /// Shared video is never offered (owner decision, 2026-12-16).
    pub fn offer(self) -> Result<OpenAiGatewayEndpoint, String> {
        match self {
            Self::Chat => Ok(OpenAiGatewayEndpoint::ChatCompletions),
            Self::Images => Ok(OpenAiGatewayEndpoint::ImagesGenerations),
            Self::Speech | Self::Transcriptions => Err(format!(
                "Pumas's gateway has no {} route to share",
                self.path()
            )),
            Self::Videos => Err(
                "shared video is not offered: Pumas has no shared result path \
                                 that leaves nothing on disk"
                    .to_string(),
            ),
        }
    }
}

/// One secret the connector needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConnectorSecret {
    /// `[a-z][a-z0-9_]*`, unique in the manifest.
    pub id: String,
    pub persistence: SecretPersistence,
    /// How a `keychain` secret is obtained. A `per_launch` secret is
    /// generated by Pumas and has none.
    #[serde(default)]
    pub obtain: Option<SecretObtain>,
    pub deliver: SecretDelivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SecretPersistence {
    /// Kept in the ADR 0016 keychain store.
    Keychain,
    /// Generated by Pumas for each launch; never stored.
    PerLaunch,
}

impl SecretPersistence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::PerLaunch => "per_launch",
        }
    }
}

/// Where a secret comes from: one result line of a one-shot command.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct SecretObtain {
    pub command: CommandName,
    /// The result line's type, matched at `results.type`.
    #[serde(rename = "type")]
    pub result_type: String,
    /// JSON pointer of the secret in that line.
    pub field: String,
}

/// How a secret reaches the process.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct SecretDelivery {
    /// Arguments that name the secret's inherited pipe; `{fd}` is its
    /// descriptor number.
    pub fd: Vec<String>,
}

/// How the connector presents the listener key to the engine.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EngineAuth {
    pub header: String,
    pub scheme: String,
    /// The id of a `per_launch` secret.
    pub secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommandName {
    Enroll,
    Configure,
    Run,
}

impl CommandName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enroll => "enroll",
            Self::Configure => "configure",
            Self::Run => "run",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Commands {
    pub enroll: CommandTemplate,
    pub configure: CommandTemplate,
    pub run: CommandTemplate,
}

impl Commands {
    pub fn get(&self, name: CommandName) -> &CommandTemplate {
        match name {
            CommandName::Enroll => &self.enroll,
            CommandName::Configure => &self.configure,
            CommandName::Run => &self.run,
        }
    }

    fn all(&self) -> [(CommandName, &CommandTemplate); 3] {
        [
            (CommandName::Enroll, &self.enroll),
            (CommandName::Configure, &self.configure),
            (CommandName::Run, &self.run),
        ]
    }
}

/// One command: its argument template and the secrets delivered to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CommandTemplate {
    pub args: Vec<String>,
    #[serde(default)]
    pub secrets: Vec<String>,
}

/// Typed controls that emit arguments. Each is optional.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Controls {
    #[serde(default)]
    pub concurrency: Option<ConcurrencyControl>,
    #[serde(default)]
    pub allow_tools: Option<BooleanControl>,
    #[serde(default)]
    pub vouched_only: Option<BooleanControl>,
}

/// Concurrent calls, up to the connector's own declared `max`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConcurrencyControl {
    /// Arguments holding `{concurrency}`.
    pub args: Vec<String>,
    pub max: u32,
}

/// A switch that emits fixed arguments when on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct BooleanControl {
    pub args: Vec<String>,
    /// Whether the switch starts on. Absent: off.
    #[serde(default)]
    pub default: bool,
}

/// The connector's event stream and how it maps to Pumas's event set.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Events {
    /// Arguments that turn the stream on.
    pub args: Vec<String>,
    pub stream: EventStream,
    pub format: EventFormat,
    pub version: EventVersion,
    /// JSON pointer of each line's event type.
    #[serde(rename = "type")]
    pub type_field: String,
    /// The connector's event types and how each maps to a Pumas event.
    pub map: BTreeMap<String, EventMapping>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventStream {
    Stdout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventFormat {
    /// One JSON object per line.
    Jsonl,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EventVersion {
    /// JSON pointer of each line's protocol version.
    pub field: String,
    pub supported: Vec<u32>,
}

/// Pumas's closed connector event set (ADR 0017 section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorEvent {
    Starting,
    Online,
    EngineDetected,
    Reconnecting,
    EngineLost,
    Call,
    Stopping,
    Stopped,
    Error,
    /// The network says something to this box, such as that there is an update.
    Notice,
}

impl ConnectorEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Online => "online",
            Self::EngineDetected => "engine_detected",
            Self::Reconnecting => "reconnecting",
            Self::EngineLost => "engine_lost",
            Self::Call => "call",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Error => "error",
            Self::Notice => "notice",
        }
    }
}

/// A connector event type's mapping: a bare Pumas event name, or the event
/// with the pointers of the fields it carries.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "serde_json::Value")]
#[non_exhaustive]
pub enum EventMapping {
    Event(ConnectorEvent),
    Detailed(Box<DetailedEventMapping>),
}

impl EventMapping {
    pub fn event(&self) -> ConnectorEvent {
        match self {
            Self::Event(event) => *event,
            Self::Detailed(detailed) => detailed.to,
        }
    }
}

impl TryFrom<serde_json::Value> for EventMapping {
    type Error = String;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        if value.is_string() {
            serde_json::from_value(value)
                .map(Self::Event)
                .map_err(|error| format!("event mapping: {error}"))
        } else {
            serde_json::from_value(value)
                .map(|detailed| Self::Detailed(Box::new(detailed)))
                .map_err(|error| format!("event mapping: {error}"))
        }
    }
}

/// A mapping that carries fields. Which fields an event may carry is fixed
/// per event (see [`DetailedEventMapping::fields`]).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct DetailedEventMapping {
    pub to: ConnectorEvent,
    /// `engine_detected`: the engine's name and version.
    #[serde(default)]
    pub engine: Option<String>,
    /// `engine_detected`: the capabilities the connector found.
    #[serde(default)]
    pub capabilities: Option<String>,
    /// `reconnecting`: the delay before the next attempt.
    #[serde(default)]
    pub retry_in_ms: Option<String>,
    /// `reconnecting`: a boolean that is true when the network refused the
    /// box token (the `keychain` secret enrolment obtained).
    #[serde(default)]
    pub token_refused: Option<String>,
    /// `call`: the call's outcome.
    #[serde(default)]
    pub outcome: Option<String>,
    /// `call`: the endpoint, read from a path.
    #[serde(default)]
    pub endpoint: Option<EndpointField>,
    /// `stopped`: the stop reason; `reconnecting`: why the connection ended.
    #[serde(default)]
    pub reason: Option<String>,
    /// `stopped`: reasons that need the user rather than a restart.
    #[serde(default)]
    pub terminal_reasons: Vec<String>,
    /// `error` and `notice`: its code.
    #[serde(default)]
    pub code: Option<String>,
    /// `error` and `notice`: its text.
    #[serde(default)]
    pub message: Option<String>,
    /// `notice`: the command that updates the connector outside Pumas. A
    /// notice that has one is about an update. Pumas never runs it.
    #[serde(default)]
    pub update_command: Option<String>,
}

impl DetailedEventMapping {
    /// The declared fields, by manifest name.
    fn fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        for (name, present) in [
            ("engine", self.engine.is_some()),
            ("capabilities", self.capabilities.is_some()),
            ("retryInMs", self.retry_in_ms.is_some()),
            ("tokenRefused", self.token_refused.is_some()),
            ("outcome", self.outcome.is_some()),
            ("endpoint", self.endpoint.is_some()),
            ("reason", self.reason.is_some()),
            ("terminalReasons", !self.terminal_reasons.is_empty()),
            ("code", self.code.is_some()),
            ("message", self.message.is_some()),
            ("updateCommand", self.update_command.is_some()),
        ] {
            if present {
                fields.push(name);
            }
        }
        fields
    }

    /// The pointer fields, by manifest name.
    fn pointers(&self) -> Vec<(&'static str, &str)> {
        [
            ("engine", &self.engine),
            ("capabilities", &self.capabilities),
            ("retryInMs", &self.retry_in_ms),
            ("tokenRefused", &self.token_refused),
            ("outcome", &self.outcome),
            ("reason", &self.reason),
            ("code", &self.code),
            ("message", &self.message),
            ("updateCommand", &self.update_command),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.as_deref().map(|value| (name, value)))
        .chain(
            self.endpoint
                .as_ref()
                .map(|endpoint| ("endpoint.field", endpoint.field.as_str())),
        )
        .collect()
    }
}

/// The fields each Pumas event may carry.
fn allowed_fields(event: ConnectorEvent) -> &'static [&'static str] {
    match event {
        ConnectorEvent::EngineDetected => &["engine", "capabilities"],
        ConnectorEvent::Reconnecting => &["retryInMs", "reason", "tokenRefused"],
        ConnectorEvent::Call => &["outcome", "endpoint"],
        ConnectorEvent::Stopped => &["reason", "terminalReasons"],
        ConnectorEvent::Error => &["code", "message"],
        ConnectorEvent::Notice => &["code", "message", "updateCommand"],
        ConnectorEvent::Starting
        | ConnectorEvent::Online
        | ConnectorEvent::EngineLost
        | ConnectorEvent::Stopping => &[],
    }
}

/// A call's endpoint: the pointer of its path and each path's endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EndpointField {
    pub field: String,
    pub paths: BTreeMap<String, ConnectorEndpoint>,
}

/// How one-shot command results are read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Results {
    /// JSON pointer of each result line's type.
    #[serde(rename = "type")]
    pub type_field: String,
    /// The line that asks the user to confirm on the network's page.
    #[serde(default)]
    pub confirm: Option<ConfirmResult>,
    /// Error codes that need the user.
    #[serde(default)]
    pub terminal: Vec<String>,
    /// Error codes that may be retried.
    #[serde(default)]
    pub retry: Vec<String>,
    /// Terminal error codes that mean the network refused the box token, so
    /// the owner must enrol again.
    #[serde(default)]
    pub token_refused: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ConfirmResult {
    #[serde(rename = "type")]
    pub result_type: String,
    /// JSON pointer of the code the user confirms.
    pub code: String,
    /// JSON pointer of when the code expires.
    pub expires_at: String,
}

/// How the connector is stopped.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Stop {
    /// Finish calls in flight, then exit.
    pub drain: StopSignal,
    /// Exit now.
    pub abort: StopSignal,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct StopSignal {
    /// The signal on macOS and Linux.
    pub signal: Signal,
    /// The console control event a drain sends on Windows, which has no
    /// signals. Pumas starts the connector in a console process group of its
    /// own and sends the event to that group. Only `drain` takes one: on
    /// Windows an abort ends the connector's process tree at once. A manifest
    /// that offers a Windows variant must declare it on `drain`.
    #[serde(default)]
    pub windows_event: Option<ConsoleEvent>,
}

/// A console control event a connector handles on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub enum ConsoleEvent {
    /// `CTRL_BREAK_EVENT`: the one console event a program can send to a
    /// process group of its own (Ctrl-C is off in such a group).
    #[serde(rename = "CTRL_BREAK_EVENT")]
    CtrlBreak,
}

/// A signal a connector handles. `SIGKILL` is not one: Pumas's process owner
/// escalates to it on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub enum Signal {
    #[serde(rename = "SIGTERM")]
    Term,
    #[serde(rename = "SIGINT")]
    Int,
    #[serde(rename = "SIGHUP")]
    Hup,
    #[serde(rename = "SIGQUIT")]
    Quit,
}

/// The variables an argument template may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum TemplateVariable {
    /// The connector listener's URL.
    EngineUrl,
    /// A file in the instance's own Pumas directory.
    ConfigPath,
    ServerUrl,
    InviteCode,
    /// Comma-separated; never substituted empty.
    SharedModels,
    /// Comma-separated; never substituted empty.
    AllowedEndpoints,
    Concurrency,
    /// A secret's descriptor number; only inside `deliver`.
    Fd,
}

impl TemplateVariable {
    pub const ALL: [Self; 8] = [
        Self::EngineUrl,
        Self::ConfigPath,
        Self::ServerUrl,
        Self::InviteCode,
        Self::SharedModels,
        Self::AllowedEndpoints,
        Self::Concurrency,
        Self::Fd,
    ];

    /// The name between the braces, such as `engine_url`.
    pub fn name(self) -> &'static str {
        match self {
            Self::EngineUrl => "engine_url",
            Self::ConfigPath => "config_path",
            Self::ServerUrl => "server_url",
            Self::InviteCode => "invite_code",
            Self::SharedModels => "shared_models",
            Self::AllowedEndpoints => "allowed_endpoints",
            Self::Concurrency => "concurrency",
            Self::Fd => "fd",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|variable| variable.name() == name)
    }
}

/// The variables in one template element, or why it is malformed.
pub fn template_variables(element: &str) -> Result<Vec<TemplateVariable>, String> {
    let mut variables = Vec::new();
    let mut rest = element;
    while let Some(open) = rest.find(['{', '}']) {
        if rest[open..].starts_with('}') {
            return Err(format!("{element:?} has a '}}' with no '{{'"));
        }
        let after = &rest[open + 1..];
        let Some(close) = after
            .find(['{', '}'])
            .filter(|at| after[*at..].starts_with('}'))
        else {
            return Err(format!("{element:?} has a '{{' with no matching '}}'"));
        };
        let name = &after[..close];
        match TemplateVariable::parse(name) {
            Some(variable) => variables.push(variable),
            None => {
                return Err(format!(
                    "{element:?} names {{{name}}}, which is not a template variable; the \
                     variables are {}",
                    TemplateVariable::ALL
                        .iter()
                        .map(|variable| format!("{{{}}}", variable.name()))
                        .collect::<Vec<_>>()
                        .join(" ")
                ))
            }
        }
        rest = &after[close + 1..];
    }
    Ok(variables)
}

impl ConnectorManifest {
    pub fn secret(&self, id: &str) -> Option<&ConnectorSecret> {
        self.connector.secrets.iter().find(|secret| secret.id == id)
    }

    /// Every schema rule this manifest breaks, beyond what decoding checks.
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
                license: Some(&self.license),
            },
            &mut fail,
        );
        release_violations(&self.release, &mut fail);
        variant_violations(&self.variants, &self.release, &mut fail);
        if let Some(presentation) = &self.presentation {
            presentation_mark_violations(presentation, &mut fail);
        }
        if let Some(storage) = &self.storage {
            if storage.versions_dir.is_some()
                || storage.active_version_marker.is_some()
                || storage.runtime_dir_segment.is_some()
            {
                fail(
                    "a connector's storage takes only appIdAliases; its install names follow its id"
                        .to_string(),
                );
            }
            for alias in &storage.app_id_aliases {
                if !is_app_id(alias) || alias == &self.id {
                    fail(format!(
                        "storage.appIdAliases entry {alias:?} is not a valid alias"
                    ));
                }
            }
        }
        let connector = &self.connector;
        network_violations(&connector.network, &mut fail);
        endpoint_violations(&connector.endpoints, &mut fail);
        let secrets = secret_violations(connector, &mut fail);
        engine_auth_violations(&connector.engine_auth, &secrets, &mut fail);
        command_violations(connector, &secrets, &mut fail);
        control_violations(&connector.controls, &mut fail);
        event_violations(&connector.events, &mut fail);
        result_violations(&connector.results, &mut fail);
        if connector.stop.drain.signal == connector.stop.abort.signal {
            fail("stop.drain and stop.abort must be different signals".to_string());
        }
        if connector.stop.abort.windows_event.is_some() {
            fail(
                "stop.abort takes no windowsEvent: on Windows an abort ends the connector's \
                 process tree at once"
                    .to_string(),
            );
        }
        let offers_windows = self.variants.iter().any(|variant| {
            variant.os == VariantOs::Windows && variant.qualification != Qualification::OutOfScope
        });
        if offers_windows && connector.stop.drain.windows_event.is_none() {
            fail(
                "a connector with a Windows variant must declare stop.drain.windowsEvent, the \
                 console event that drains it there"
                    .to_string(),
            );
        }
        reasons
    }
}

/// A JSON pointer (RFC 6901): empty, or `/` then tokens.
fn is_json_pointer(value: &str) -> bool {
    value.is_empty() || (value.starts_with('/') && !value.chars().any(char::is_control))
}

/// `[a-z][a-z0-9_]*`: secret ids, disclosure names, codes and event types.
fn is_snake_name(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('a'..='z'))
        && value.len() <= 64
        && chars.all(|ch| matches!(ch, 'a'..='z' | '0'..='9' | '_'))
}

pub(super) fn is_https_url(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

fn is_one_word(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Text the desktop shows as one line: not blank, no control characters.
pub(super) fn is_one_line_text(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn network_violations(network: &Network, fail: &mut impl FnMut(String)) {
    if !is_app_id(&network.id) {
        fail(format!(
            "connector.network.id {:?} is not a valid id",
            network.id
        ));
    }
    if network.display_name.trim().is_empty() {
        fail("connector.network.displayName must not be empty".to_string());
    }
    for (field, value) in [
        ("homepage", &network.homepage),
        ("defaultServer", &network.default_server),
    ] {
        if !is_https_url(value) {
            fail(format!(
                "connector.network.{field} {value:?} must be an https URL"
            ));
        }
    }
    if let Some(url) = &network.enroll_url {
        if !is_https_url(url) {
            fail(format!(
                "connector.network.enrollUrl {url:?} must be an https URL"
            ));
        }
    }
    if let Some(label) = &network.enroll_code_label {
        if !is_one_line_text(label) {
            fail(format!(
                "connector.network.enrollCodeLabel {label:?} must be one line of text"
            ));
        }
    }
    if let Some(steps) = &network.enroll_steps {
        if steps.is_empty() {
            fail(
                "connector.network.enrollSteps must name at least one step, or be left out"
                    .to_string(),
            );
        }
        for step in steps {
            if !is_one_line_text(step) {
                fail(format!(
                    "connector.network.enrollSteps entry {step:?} must be one line of text"
                ));
            }
        }
    }
    for EnrollHint { message, hint } in &network.enroll_hints {
        if !is_one_line_text(message) || !is_one_line_text(hint) {
            fail(format!(
                "connector.network.enrollHints entry {message:?} must have one line of text for \
                 its message and its hint"
            ));
        }
    }
    for other in &network.other_codes {
        if !is_one_word(&other.prefix) {
            fail(format!(
                "connector.network.otherCodes prefix {:?} must be one word",
                other.prefix
            ));
        }
        if !is_one_line_text(&other.reason) {
            fail(format!(
                "connector.network.otherCodes reason {:?} must be one line of text",
                other.reason
            ));
        }
    }
    for command in &network.enroll_commands {
        if command.before.is_empty() || !command.before.iter().all(|word| is_one_word(word)) {
            fail(format!(
                "connector.network.enrollCommands before {:?} must name the words before the code",
                command.before
            ));
        }
        for (field, value) in [
            ("serverVariable", &command.server_variable),
            ("serverFlag", &command.server_flag),
        ] {
            if let Some(value) = value {
                if !is_one_word(value) || value.contains('=') {
                    fail(format!(
                        "connector.network.enrollCommands {field} {value:?} must be one name"
                    ));
                }
            }
        }
    }
    for link in &network.links {
        if !is_one_line_text(&link.label) {
            fail(format!(
                "connector.network.links label {:?} must be one line of text",
                link.label
            ));
        }
        let rest = link.path.replace(NetworkLink::BOX, "box");
        if !is_one_word(&rest)
            || !rest.starts_with('/')
            || rest.contains(['{', '}', '\\'])
            || rest.starts_with("//")
        {
            fail(format!(
                "connector.network.links path {:?} must be a path on the network's server, in \
                 which {{box}} may stand for the enrolled box",
                link.path
            ));
        }
    }
    if network.discloses.is_empty() {
        fail(
            "connector.network.discloses must name what the network's operator receives, for \
             the sharing notice"
                .to_string(),
        );
    }
    let mut seen = BTreeSet::new();
    for item in &network.discloses {
        if !is_snake_name(item) {
            fail(format!(
                "connector.network.discloses entry {item:?} must be a snake_case name"
            ));
        }
        if !seen.insert(item) {
            fail(format!(
                "connector.network.discloses entry {item:?} is listed twice"
            ));
        }
    }
}

fn endpoint_violations(endpoints: &[ConnectorEndpoint], fail: &mut impl FnMut(String)) {
    if endpoints.is_empty() {
        fail("connector.endpoints must name at least one endpoint".to_string());
    }
    let mut seen = BTreeSet::new();
    for endpoint in endpoints {
        if !seen.insert(*endpoint) {
            fail(format!(
                "connector endpoint {} is listed twice",
                endpoint.as_str()
            ));
        }
    }
}

/// Checks one argument vector. `allowed` is the set of variables it may
/// name; `place` names it in reasons.
fn template_violations(
    place: &str,
    args: &[String],
    allowed: &[TemplateVariable],
    fail: &mut impl FnMut(String),
) -> Vec<TemplateVariable> {
    let mut found = Vec::new();
    for element in args {
        if element.is_empty() || element.chars().any(char::is_control) {
            fail(format!(
                "{place} has an empty argument or one with control characters"
            ));
            continue;
        }
        match template_variables(element) {
            Err(reason) => fail(format!("{place}: {reason}")),
            Ok(variables) => {
                for variable in variables {
                    if !allowed.contains(&variable) {
                        fail(if variable == TemplateVariable::Fd {
                            format!(
                                "{place} names {{fd}}, which appears only in a secret's deliver"
                            )
                        } else {
                            format!("{place} may not name {{{}}}", variable.name())
                        });
                    }
                    found.push(variable);
                }
            }
        }
    }
    found
}

/// Every variable except `{fd}`.
const COMMAND_VARIABLES: [TemplateVariable; 7] = [
    TemplateVariable::EngineUrl,
    TemplateVariable::ConfigPath,
    TemplateVariable::ServerUrl,
    TemplateVariable::InviteCode,
    TemplateVariable::SharedModels,
    TemplateVariable::AllowedEndpoints,
    TemplateVariable::Concurrency,
];

/// Checks the secrets and returns their persistence by id.
fn secret_violations<'a>(
    connector: &'a Connector,
    fail: &mut impl FnMut(String),
) -> BTreeMap<&'a str, SecretPersistence> {
    let mut secrets = BTreeMap::new();
    for secret in &connector.secrets {
        let id = &secret.id;
        if !is_snake_name(id) {
            fail(format!(
                "connector secret id {id:?} must be a snake_case name"
            ));
        }
        if secrets.insert(id.as_str(), secret.persistence).is_some() {
            fail(format!("connector secret {id:?} is declared twice"));
        }
        match (secret.persistence, &secret.obtain) {
            (SecretPersistence::Keychain, None) => fail(format!(
                "keychain secret {id:?} must say how it is obtained"
            )),
            (SecretPersistence::PerLaunch, Some(_)) => fail(format!(
                "per_launch secret {id:?} is generated by Pumas and takes no obtain"
            )),
            (_, Some(obtain)) => {
                if !is_snake_name(&obtain.result_type) {
                    fail(format!(
                        "secret {id:?} obtain.type {:?} must be a result type name",
                        obtain.result_type
                    ));
                }
                if obtain.field.is_empty() || !is_json_pointer(&obtain.field) {
                    fail(format!(
                        "secret {id:?} obtain.field {:?} must be a JSON pointer to the field",
                        obtain.field
                    ));
                }
                if connector.commands.get(obtain.command).secrets.contains(id) {
                    fail(format!(
                        "secret {id:?} is obtained from {}, which cannot also receive it",
                        obtain.command.as_str()
                    ));
                }
            }
            (SecretPersistence::PerLaunch, None) => {}
        }
        let place = format!("secret {id:?} deliver.fd");
        let variables =
            template_violations(&place, &secret.deliver.fd, &[TemplateVariable::Fd], fail);
        if variables
            .iter()
            .filter(|variable| **variable == TemplateVariable::Fd)
            .count()
            != 1
        {
            fail(format!("{place} must name {{fd}} exactly once"));
        }
    }
    secrets
}

fn engine_auth_violations(
    auth: &EngineAuth,
    secrets: &BTreeMap<&str, SecretPersistence>,
    fail: &mut impl FnMut(String),
) {
    let is_token = |value: &str| {
        !value.is_empty()
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(ch))
    };
    if !is_token(&auth.header) {
        fail(format!(
            "connector.engineAuth.header {:?} must be an HTTP header name",
            auth.header
        ));
    }
    if !is_token(&auth.scheme) {
        fail(format!(
            "connector.engineAuth.scheme {:?} must be an HTTP auth scheme such as \"Bearer\"",
            auth.scheme
        ));
    }
    match secrets.get(auth.secret.as_str()) {
        None => fail(format!(
            "connector.engineAuth.secret {:?} is not a declared secret",
            auth.secret
        )),
        Some(SecretPersistence::Keychain) => fail(format!(
            "connector.engineAuth.secret {:?} must be a per_launch secret; the listener key \
             dies with the launch",
            auth.secret
        )),
        Some(SecretPersistence::PerLaunch) => {}
    }
}

fn command_violations(
    connector: &Connector,
    secrets: &BTreeMap<&str, SecretPersistence>,
    fail: &mut impl FnMut(String),
) {
    for (name, command) in connector.commands.all() {
        let place = format!("connector.commands.{}.args", name.as_str());
        if command.args.is_empty() {
            fail(format!("{place} must not be empty"));
        }
        template_violations(&place, &command.args, &COMMAND_VARIABLES, fail);
        let mut seen = BTreeSet::new();
        for secret in &command.secrets {
            if !secrets.contains_key(secret.as_str()) {
                fail(format!(
                    "connector.commands.{} names secret {secret:?}, which connector.secrets \
                     does not declare",
                    name.as_str()
                ));
            }
            if !seen.insert(secret) {
                fail(format!(
                    "connector.commands.{} names secret {secret:?} twice",
                    name.as_str()
                ));
            }
        }
    }
}

fn control_violations(controls: &Controls, fail: &mut impl FnMut(String)) {
    if let Some(concurrency) = &controls.concurrency {
        let place = "connector.controls.concurrency.args";
        let variables = template_violations(
            place,
            &concurrency.args,
            &[TemplateVariable::Concurrency],
            fail,
        );
        if !variables.contains(&TemplateVariable::Concurrency) {
            fail(format!("{place} must name {{concurrency}}"));
        }
        if concurrency.max == 0 {
            fail("connector.controls.concurrency.max must be at least 1".to_string());
        }
    }
    for (name, control) in [
        ("allowTools", &controls.allow_tools),
        ("vouchedOnly", &controls.vouched_only),
    ] {
        if let Some(control) = control {
            let place = format!("connector.controls.{name}.args");
            if control.args.is_empty() {
                fail(format!("{place} must not be empty"));
            }
            template_violations(&place, &control.args, &[], fail);
        }
    }
}

fn event_violations(events: &Events, fail: &mut impl FnMut(String)) {
    template_violations("connector.events.args", &events.args, &[], fail);
    if events.args.is_empty() {
        fail("connector.events.args must not be empty".to_string());
    }
    for (field, pointer) in [
        ("version.field", &events.version.field),
        ("type", &events.type_field),
    ] {
        if pointer.is_empty() || !is_json_pointer(pointer) {
            fail(format!(
                "connector.events.{field} {pointer:?} must be a JSON pointer"
            ));
        }
    }
    if events.version.supported.is_empty() {
        fail("connector.events.version.supported must name at least one version".to_string());
    }
    if events.map.is_empty() {
        fail("connector.events.map must map at least one event".to_string());
    }
    for (name, mapping) in &events.map {
        if !is_snake_name(name) {
            fail(format!(
                "connector.events.map key {name:?} must be an event type name"
            ));
        }
        let EventMapping::Detailed(detailed) = mapping else {
            continue;
        };
        let allowed = allowed_fields(detailed.to);
        for field in detailed.fields() {
            if !allowed.contains(&field) {
                fail(format!(
                    "connector.events.map.{name} maps to {}, which carries no `{field}`",
                    detailed.to.as_str()
                ));
            }
        }
        for (field, pointer) in detailed.pointers() {
            if pointer.is_empty() || !is_json_pointer(pointer) {
                fail(format!(
                    "connector.events.map.{name}.{field} {pointer:?} must be a JSON pointer"
                ));
            }
        }
        if let Some(endpoint) = &detailed.endpoint {
            for path in endpoint.paths.keys() {
                if !path.starts_with('/') || path.chars().any(char::is_whitespace) {
                    fail(format!(
                        "connector.events.map.{name}.endpoint path {path:?} must be an absolute \
                         URL path"
                    ));
                }
            }
        }
        for reason in &detailed.terminal_reasons {
            if !is_snake_name(reason) {
                fail(format!(
                    "connector.events.map.{name}.terminalReasons entry {reason:?} must be a \
                     snake_case name"
                ));
            }
        }
    }
}

fn result_violations(results: &Results, fail: &mut impl FnMut(String)) {
    if results.type_field.is_empty() || !is_json_pointer(&results.type_field) {
        fail(format!(
            "connector.results.type {:?} must be a JSON pointer",
            results.type_field
        ));
    }
    if let Some(confirm) = &results.confirm {
        if !is_snake_name(&confirm.result_type) {
            fail(format!(
                "connector.results.confirm.type {:?} must be a result type name",
                confirm.result_type
            ));
        }
        for (field, pointer) in [("code", &confirm.code), ("expiresAt", &confirm.expires_at)] {
            if pointer.is_empty() || !is_json_pointer(pointer) {
                fail(format!(
                    "connector.results.confirm.{field} {pointer:?} must be a JSON pointer"
                ));
            }
        }
    }
    let mut seen = BTreeSet::new();
    for code in results.terminal.iter().chain(&results.retry) {
        if !is_snake_name(code) {
            fail(format!(
                "connector.results error code {code:?} must be a snake_case name"
            ));
        }
        if !seen.insert(code) {
            fail(format!(
                "connector.results error code {code:?} is listed twice; a code is terminal or \
                 retried, not both"
            ));
        }
    }
    for code in &results.token_refused {
        if !results.terminal.contains(code) {
            fail(format!(
                "connector.results.tokenRefused code {code:?} must be terminal: a refused token \
                 needs the owner to enrol again"
            ));
        }
    }
}

#[cfg(test)]
#[path = "connector_tests.rs"]
mod tests;
