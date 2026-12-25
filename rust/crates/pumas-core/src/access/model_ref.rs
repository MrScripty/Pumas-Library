//! Which model, local or remote.

use super::AccessError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// Where a model's work runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLocation {
    /// On this machine.
    Local,
    /// Elsewhere: at a provider.
    Remote,
}

/// One model, by the id the policy, the usage ledger and discovery share.
///
/// A library model is its library id (`llm/qwen/qwen3-8b`). A provider's
/// model is `<provider id>:<provider's model id>`. An id is remote exactly
/// when the text before its first `:` is a provider id:
/// `ollama-cloud:gemma4:31b` is `gemma4:31b` at `ollama-cloud`. A library id
/// has a `/` before any `:` its folder names hold, so it is not.
///
/// This is an identity, not a request's `model` field: a served alias may
/// hold `:` and must be resolved to its library id first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(
    feature = "contract-schema",
    derive(schemars::JsonSchema),
    schemars(with = "String")
)]
pub enum ModelRef {
    Local(String),
    Remote { provider: String, model: String },
}

fn valid_part(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

/// The provider id and model id that `id` is made of, if it is a provider's.
fn provider_split(id: &str) -> Option<(&str, &str)> {
    id.split_once(':')
        .filter(|(provider, _)| crate::plugins::is_manifest_id(provider))
}

impl ModelRef {
    /// The library model `id`.
    pub fn local(id: impl Into<String>) -> Result<Self, AccessError> {
        let id = id.into();
        if valid_part(&id) && provider_split(&id).is_none() {
            Ok(Self::Local(id))
        } else {
            Err(AccessError::invalid(format!(
                "{id:?} is not a library model id"
            )))
        }
    }

    /// The model a provider calls `model`.
    pub fn remote(
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, AccessError> {
        let (provider, model) = (provider.into(), model.into());
        if !crate::plugins::is_manifest_id(&provider) {
            return Err(AccessError::invalid(format!(
                "{provider:?} is not a provider id (lowercase letters, digits and '-', starting with a letter)"
            )));
        }
        if !valid_part(&model) {
            return Err(AccessError::invalid(format!(
                "{model:?} is not a model id of the provider {provider}"
            )));
        }
        Ok(Self::Remote { provider, model })
    }

    /// The provider of a remote model; `None` for a library model.
    pub fn provider(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Remote { provider, .. } => Some(provider),
        }
    }

    /// Whether the model is a library model or a provider's. A library model
    /// served by an external profile on another machine is still `Local`
    /// here: its files are the library's.
    pub fn location(&self) -> ExecutionLocation {
        match self {
            Self::Local(_) => ExecutionLocation::Local,
            Self::Remote { .. } => ExecutionLocation::Remote,
        }
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(id) => f.write_str(id),
            Self::Remote { provider, model } => write!(f, "{provider}:{model}"),
        }
    }
}

impl FromStr for ModelRef {
    type Err = AccessError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match provider_split(value) {
            Some((provider, model)) => Self::remote(provider, model),
            None => Self::local(value),
        }
    }
}

impl Serialize for ModelRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ModelRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}
