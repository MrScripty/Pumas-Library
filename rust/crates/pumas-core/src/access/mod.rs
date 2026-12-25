//! The one access policy (ADR 0018 section 6): who may use which model.
//!
//! A **principal** is who is calling: the owner, a plugin, or an endpoint
//! key. It is established by the connection, never by the request body. A
//! **grant** lets a principal use the models a **selector** names, for every
//! operation or for some. There are no deny rules: what is not granted is
//! refused. [`AccessPolicy::decide`] is the only function that answers whether
//! a principal may use a model, and every refusal carries a code and a reason.
//!
//! A model is named by a [`ModelRef`]: a library model by its library id, a
//! provider's model by `<provider id>:<provider's model id>`. Selectors cover
//! both kinds.
//!
//! Grants and key records are settings, saved in one file. The value of an
//! endpoint key is never in it: that lives in the secret store (ADR 0016)
//! and is given out once, when the key is made or rotated.
//!
//! Whether a model can answer now (loaded, reachable) is not access, and is
//! not decided here.

mod decision;
mod grant;
mod keys;
mod model_ref;
mod policy;
mod principal;

#[cfg(test)]
mod tests;

pub use decision::{AccessQuery, Decision, Denial, DenialCode};
pub use grant::{Grant, GrantRequest, ModelSelector, OperationName, OWNER_LOCAL_GRANT};
pub use keys::{
    EndpointKeyRecord, IssuedEndpointKey, KeyRefusal, KeyRefusalCode, RevokedEndpointKey,
};
pub use model_ref::{ExecutionLocation, ModelRef};
pub use policy::{AccessPolicy, AccessSnapshot, POLICY_FILE};
pub use principal::Principal;

/// Why the policy refused a change. The reason is safe to show the owner and
/// never holds a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessError {
    kind: AccessErrorKind,
    reason: String,
}

/// What kind of refusal an [`AccessError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccessErrorKind {
    /// The request is not valid.
    Invalid,
    /// It names a grant or key that does not exist.
    NotFound,
    /// The policy file or the secret store could not be read or written.
    Unavailable,
}

impl AccessError {
    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self {
            kind: AccessErrorKind::Invalid,
            reason: reason.into(),
        }
    }

    pub(crate) fn not_found(reason: impl Into<String>) -> Self {
        Self {
            kind: AccessErrorKind::NotFound,
            reason: reason.into(),
        }
    }

    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            kind: AccessErrorKind::Unavailable,
            reason: reason.into(),
        }
    }

    pub fn kind(&self) -> AccessErrorKind {
        self.kind
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for AccessError {}

impl From<AccessError> for crate::PumasError {
    fn from(error: AccessError) -> Self {
        match error.kind {
            AccessErrorKind::Invalid | AccessErrorKind::NotFound => Self::Validation {
                field: "access".into(),
                message: error.reason,
            },
            AccessErrorKind::Unavailable => Self::Other(error.reason),
        }
    }
}
