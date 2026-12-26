//! What a principal is allowed to use.

use super::{AccessError, ExecutionLocation, ModelRef, Principal};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// The id of the built-in grant: the owner may use every local model. It is
/// not saved and cannot be removed.
pub const OWNER_LOCAL_GRANT: &str = "owner-local-models";

/// The name of something a model does: a capability of the model-operations
/// contract (`chat_generation`) or an OpenAI endpoint (`chat`).
///
/// The policy compares names; the routes own which names exist and refuse
/// others when a grant is set.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct OperationName(String);

impl OperationName {
    pub fn parse(name: impl Into<String>) -> Result<Self, AccessError> {
        let name = name.into();
        let mut chars = name.chars();
        if matches!(chars.next(), Some('a'..='z'))
            && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
        {
            Ok(Self(name))
        } else {
            Err(AccessError::invalid(format!(
                "{name:?} is not an operation name"
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OperationName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for OperationName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Which models a grant covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelSelector {
    /// One model: a library id, or `<provider id>:<provider's model id>`.
    Model { model: ModelRef },
    /// Every model of one remote provider, including ones it adds later.
    Provider { provider: String },
    /// Every library model.
    AllLocal {},
    /// Every model of every remote provider.
    AllRemote {},
}

impl ModelSelector {
    /// Whether the selector covers `model`.
    pub fn covers(&self, model: &ModelRef) -> bool {
        match self {
            Self::Model { model: selected } => selected == model,
            Self::Provider { provider } => model.provider() == Some(provider),
            Self::AllLocal {} => model.location() == ExecutionLocation::Local,
            Self::AllRemote {} => model.location() == ExecutionLocation::Remote,
        }
    }

    pub(super) fn validate(&self) -> Result<(), AccessError> {
        match self {
            Self::Provider { provider } if !crate::plugins::is_manifest_id(provider) => Err(
                AccessError::invalid(format!("{provider:?} is not a provider id")),
            ),
            // Its parts are public, so they may not make one written id.
            Self::Model { model } if model.to_string().parse().as_ref() != Ok(model) => Err(
                AccessError::invalid(format!("\"{model}\" does not name one model")),
            ),
            _ => Ok(()),
        }
    }
}

/// A principal's permission to use the models a selector names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub id: String,
    pub principal: Principal,
    pub selector: ModelSelector,
    /// The operations granted. Absent: every operation the model offers. An
    /// empty list grants none, and keeps the choice of model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operations: Option<BTreeSet<OperationName>>,
    /// The name the principal's callers know a single model by, where they
    /// do not see library ids (a connector's network).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// RFC 3339. Absent on the built-in grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

impl Grant {
    /// Whether the grant covers `model`, whatever the operation.
    pub fn covers_model(&self, model: &ModelRef) -> bool {
        self.selector.covers(model)
            && !(shares_cloud_models_unnamed(&self.principal, &self.selector)
                && model.location() == ExecutionLocation::Remote)
    }

    /// Whether the grant covers an operation that goes by any of `names`.
    /// No name asks whether any operation at all is granted.
    pub fn covers_operation(&self, names: &[OperationName]) -> bool {
        match &self.operations {
            None => true,
            Some(granted) if names.is_empty() => !granted.is_empty(),
            Some(granted) => names.iter().any(|name| granted.contains(name)),
        }
    }
}

/// Whether the grant would give a plugin's callers cloud models that the owner
/// did not name. They are strangers who spend the owner's money, so each model
/// is the owner's choice, also one the provider adds later.
fn shares_cloud_models_unnamed(principal: &Principal, selector: &ModelSelector) -> bool {
    matches!(principal, Principal::Plugin(_))
        && matches!(
            selector,
            ModelSelector::Provider { .. } | ModelSelector::AllRemote {}
        )
}

/// A grant to set: the grant of the same principal and selector is replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRequest {
    pub principal: Principal,
    pub selector: ModelSelector,
    pub operations: Option<BTreeSet<OperationName>>,
    pub alias: Option<String>,
}

impl GrantRequest {
    /// Every operation of the models `selector` names.
    pub fn new(principal: Principal, selector: ModelSelector) -> Self {
        Self {
            principal,
            selector,
            operations: None,
            alias: None,
        }
    }

    pub fn with_operations(mut self, operations: impl IntoIterator<Item = OperationName>) -> Self {
        self.operations = Some(operations.into_iter().collect());
        self
    }

    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    pub(super) fn validate(&self) -> Result<(), AccessError> {
        self.selector.validate()?;
        if self.principal == Principal::Owner
            && matches!(
                &self.selector,
                ModelSelector::AllLocal {}
                    | ModelSelector::Model {
                        model: ModelRef::Local(_)
                    }
            )
        {
            return Err(AccessError::invalid(
                "the owner may already use every local model; this cannot be narrowed",
            ));
        }
        if shares_cloud_models_unnamed(&self.principal, &self.selector) {
            return Err(AccessError::invalid(
                "cloud models are shared one by one: name the model to share",
            ));
        }
        if let Some(alias) = &self.alias {
            if !matches!(self.selector, ModelSelector::Model { .. }) {
                return Err(AccessError::invalid(
                    "only a grant of a single model can give it a name",
                ));
            }
            if alias.trim().is_empty() {
                return Err(AccessError::invalid("a granted model's name is empty"));
            }
        }
        Ok(())
    }
}
