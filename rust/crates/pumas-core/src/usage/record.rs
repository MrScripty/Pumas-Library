//! What is recorded about one request.

use crate::access::Principal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The answer was delivered.
    Completed,
    /// The model or its runtime answered with an error.
    Failed,
    /// The caller left, or Pumas stopped the request.
    Cancelled,
    /// Refused before any model ran. The record has the code.
    Refused,
    /// The runtime received the request and its result cannot be known, such
    /// as when its answer broke off.
    /// Also a request that was running when Pumas was killed.
    Unknown,
}

impl Outcome {
    pub const ALL: [Self; 5] = [
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Refused,
        Self::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }

    pub(super) fn parse(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|outcome| outcome.as_str() == name)
            .unwrap_or(Self::Unknown)
    }
}

/// What a refused request had asked a shared cloud model for. Only these are
/// kept: the caller is a stranger, and what it wrote is not the owner's to
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AskedFor {
    Image,
    /// More than the model does by itself.
    MoreThinking,
    Tools,
    /// Another field that Pumas knows.
    KnownField,
    UnknownField,
}

impl AskedFor {
    pub const ALL: [Self; 5] = [
        Self::Image,
        Self::MoreThinking,
        Self::Tools,
        Self::KnownField,
        Self::UnknownField,
    ];
}

/// A unit that a response reports usage in. The number of requests is each
/// report's own count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum UsageUnit {
    InputTokens,
    OutputTokens,
    /// Of the input tokens, those read from a cache.
    CachedInputTokens,
    /// Of the output tokens, those spent on reasoning.
    ReasoningTokens,
    Images,
    AudioSeconds,
    SearchCalls,
}

impl UsageUnit {
    pub const ALL: [Self; 7] = [
        Self::InputTokens,
        Self::OutputTokens,
        Self::CachedInputTokens,
        Self::ReasoningTokens,
        Self::Images,
        Self::AudioSeconds,
        Self::SearchCalls,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputTokens => "input_tokens",
            Self::OutputTokens => "output_tokens",
            Self::CachedInputTokens => "cached_input_tokens",
            Self::ReasoningTokens => "reasoning_tokens",
            Self::Images => "images",
            Self::AudioSeconds => "audio_seconds",
            Self::SearchCalls => "search_calls",
        }
    }
}

/// Usage by unit, as reported. A unit that was not reported is absent; it is
/// never estimated.
pub type UsageAmounts = BTreeMap<UsageUnit, f64>;

/// The app a request says it comes from, for reports only.
pub const APP_HEADER: &str = "x-pumas-app";
/// The group a request says it belongs to, for reports only.
pub const GROUP_HEADER: &str = "x-pumas-group";

/// The app or group a caller says it is. Anyone can declare any label, so it
/// is for reports and is never trusted for access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label(String);

impl Label {
    /// A label is one line of visible text, up to 128 characters. Other text
    /// is no label.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        (!text.is_empty() && text.chars().count() <= 128 && !text.chars().any(char::is_control))
            .then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which enrolment and session of a connector a call came through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorScope {
    pub enrolment: String,
    pub session: String,
}

/// The code of a call that a connector refused before Pumas saw it.
pub const REFUSED_BY_CONNECTOR: &str = "refused_by_connector";

/// What is known when a request arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestStart {
    /// Where it entered: a path, `rpc` or a connector's listener.
    pub route: String,
    pub principal: Principal,
    /// The label of whoever holds the endpoint key, as it is now.
    pub user: Option<String>,
    pub app: Option<Label>,
    pub group: Option<Label>,
    pub connector: Option<ConnectorScope>,
}

impl RequestStart {
    pub fn new(route: impl Into<String>, principal: Principal) -> Self {
        Self {
            route: route.into(),
            principal,
            user: None,
            app: None,
            group: None,
            connector: None,
        }
    }
}

/// Totals an earlier version kept as counters, taken over as records that
/// each stand for several calls.
#[derive(Debug, Clone, PartialEq)]
pub struct CarriedOver {
    pub start: RequestStart,
    /// When the counting began, RFC 3339.
    pub since: String,
    /// The operation, how its calls ended, the code of a refusal, and how
    /// many there were.
    pub calls: Vec<(String, Outcome, Option<String>, u64)>,
    /// Usage of all these calls together.
    pub usage: UsageAmounts,
}
