//! The answer to "may this principal use this model?".

use super::{ModelRef, OperationName, Principal};
use serde::{Deserialize, Serialize};

/// What is asked of the policy.
#[derive(Debug, Clone, Copy)]
pub struct AccessQuery<'a> {
    pub principal: &'a Principal,
    pub model: &'a ModelRef,
    /// Whether the model exists: it is served or in the library, or in its
    /// provider's catalog. The caller has already looked it up.
    pub model_exists: bool,
    /// The names the operation goes by: its OpenAI endpoint and its
    /// capability. Empty asks whether any operation is allowed.
    pub operation: &'a [OperationName],
}

/// The policy's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Allowed, by the grant with this id.
    Allow {
        grant: String,
    },
    Deny(Denial),
}

impl Decision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }

    /// The denial, if denied.
    pub fn denied(self) -> Option<Denial> {
        match self {
            Self::Allow { .. } => None,
            Self::Deny(denial) => Some(denial),
        }
    }
}

/// Why the policy denies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    pub code: DenialCode,
    /// Names neither the model nor its library id, so it can be given to a
    /// caller that knows the model by another name.
    pub reason: String,
}

/// The step of the decision that denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DenialCode {
    /// Pumas has no such key or plugin.
    UnknownPrincipal,
    /// The key was revoked, or the plugin's enrolment was removed.
    PrincipalNotCurrent,
    /// The model is neither served, in the library, nor in a provider's
    /// catalog.
    UnknownModel,
    /// No grant covers the model.
    ModelNotGranted,
    /// A grant covers the model, but not this operation.
    OperationNotGranted,
    /// The saved policy could not be read, so nothing beyond the built-in
    /// grant can be allowed.
    PolicyUnavailable,
}
