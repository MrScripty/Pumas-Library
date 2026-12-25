//! The access policy's JSON-RPC methods (ADR 0018 section 6): grants,
//! endpoint keys and the decision, for the desktop.
//!
//! Every answer has `success`; a refused change has `success: false` and the
//! `reason`. An endpoint key's value is only in the answer that makes or
//! rotates it.

use pumas_library::access::{
    DenialCode, EndpointKeyRecord, Grant, ModelRef, ModelSelector, OperationName, Principal,
    OWNER_LOCAL_GRANT,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// `get_access_policy`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AccessPolicyOutcome {
    pub(crate) success: bool,
    /// Everyone a grant can name: the owner, each plugin that uses models,
    /// and each key that is not revoked.
    pub(crate) principals: Vec<AccessPrincipal>,
    /// The built-in grant first, then the owner's in the order they were set.
    pub(crate) grants: Vec<AccessGrant>,
    /// Every key made, revoked ones included.
    pub(crate) keys: Vec<EndpointKeyRecord>,
    /// Whether `/v1` and model operations refuse requests without a key.
    pub(crate) require_endpoint_key: bool,
    /// The operations a grant can name, each once. The name of an OpenAI
    /// endpoint, such as `chat`, can be used too.
    pub(crate) operations: BTreeSet<OperationName>,
    /// Why the saved policy cannot be used, when it cannot: only the
    /// built-in grant then applies and no change is accepted.
    pub(crate) unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AccessPrincipal {
    /// `owner`, `plugin:<plugin id>` or `endpoint_key:<key id>`.
    pub(crate) principal: Principal,
    /// The plugin's display name or the key's label.
    pub(crate) name: String,
    /// Whether its models are chosen one by one, each shared under a name (a
    /// connector's).
    pub(crate) shares_by_name: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AccessGrant {
    pub(crate) id: String,
    pub(crate) principal: Principal,
    pub(crate) selector: ModelSelector,
    /// The operations granted; null for everything the models do.
    pub(crate) operations: Option<BTreeSet<OperationName>>,
    /// The name a connector's network knows the model by.
    pub(crate) alias: Option<String>,
    /// RFC 3339; null for the built-in grant.
    pub(crate) created_at: Option<String>,
    /// Part of Pumas: it can be neither changed nor removed.
    pub(crate) built_in: bool,
}

impl From<Grant> for AccessGrant {
    fn from(grant: Grant) -> Self {
        Self {
            built_in: grant.id == OWNER_LOCAL_GRANT,
            id: grant.id,
            principal: grant.principal,
            selector: grant.selector,
            operations: grant.operations,
            alias: grant.alias,
            created_at: grant.created_at,
        }
    }
}

/// `set_access_grant`: replaces the grant of the same principal and models.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetAccessGrantParams {
    pub(crate) principal: Principal,
    pub(crate) selector: ModelSelector,
    /// Capability or OpenAI endpoint names. Absent: everything the models do.
    #[serde(default)]
    pub(crate) operations: Option<BTreeSet<OperationName>>,
    /// The name a connector's network knows the model by. Absent: the last
    /// part of its id. Only for a connector.
    #[serde(default)]
    pub(crate) alias: Option<String>,
}

/// `remove_access_grant`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveAccessGrantParams {
    pub(crate) grant_id: String,
}

/// `check_access`: the decision, without a request.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckAccessParams {
    pub(crate) principal: Principal,
    /// A library id, or `<provider id>:<provider's model id>`.
    pub(crate) model_id: ModelRef,
    /// Absent: whether it may be used for anything.
    #[serde(default)]
    pub(crate) operation: Option<OperationName>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckAccessOutcome {
    pub(crate) success: bool,
    pub(crate) allowed: bool,
    /// The grant that allows it.
    pub(crate) grant_id: Option<String>,
    /// Why it is denied.
    pub(crate) code: Option<DenialCode>,
    pub(crate) reason: Option<String>,
}

/// The answer of a grant change.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AccessGrantOutcome {
    pub(crate) success: bool,
    /// The grant as it is now, or as it was when removed.
    pub(crate) grant: Option<AccessGrant>,
    pub(crate) reason: Option<String>,
}

/// `set_access_settings`: each field present replaces that setting.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetAccessSettingsParams {
    #[serde(default)]
    pub(crate) require_endpoint_key: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AccessSettingsOutcome {
    pub(crate) success: bool,
    pub(crate) require_endpoint_key: bool,
    pub(crate) reason: Option<String>,
}

/// `create_endpoint_key`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateEndpointKeyParams {
    pub(crate) label: String,
    /// Whoever holds the key; keys with the same user are grouped in reports.
    #[serde(default)]
    pub(crate) user: Option<String>,
}

/// `rotate_endpoint_key` and `revoke_endpoint_key`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct EndpointKeyParams {
    pub(crate) key_id: String,
}

/// The answer of a key change.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct EndpointKeyOutcome {
    pub(crate) success: bool,
    pub(crate) key: Option<EndpointKeyRecord>,
    /// The key's value, when it was just made or rotated. It is not given
    /// out again.
    pub(crate) value: Option<String>,
    /// Why the change was refused; or, for a key revoked all the same, why
    /// its value is still in the OS keychain.
    pub(crate) reason: Option<String>,
}
