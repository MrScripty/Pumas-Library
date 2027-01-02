//! Who is calling.

use super::AccessError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// Who a request belongs to, established by its connection and never by its
/// body. Written as `owner`, `plugin:<plugin id>` or `endpoint_key:<key id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(
    feature = "contract-schema",
    derive(schemars::JsonSchema),
    schemars(with = "String")
)]
pub enum Principal {
    /// The person at this machine: a request on the main loopback listener
    /// with no endpoint key.
    Owner,
    /// A plugin, by the id of its manifest. A connector's shared callers are
    /// all this one principal.
    Plugin(String),
    /// The holder of an endpoint key, by the key's id.
    EndpointKey(String),
}

impl Principal {
    /// A plugin's principal, or why the id is not one.
    pub fn plugin(id: impl Into<String>) -> Result<Self, AccessError> {
        let id = id.into();
        if crate::plugins::is_manifest_id(&id) {
            Ok(Self::Plugin(id))
        } else {
            Err(AccessError::invalid(
                "a plugin id is lowercase letters, digits and '-', starting with a letter",
            ))
        }
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("owner"),
            Self::Plugin(id) => write!(f, "plugin:{id}"),
            Self::EndpointKey(id) => write!(f, "endpoint_key:{id}"),
        }
    }
}

impl FromStr for Principal {
    type Err = AccessError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.split_once(':') {
            None if value == "owner" => Ok(Self::Owner),
            Some(("plugin", id)) => Self::plugin(id),
            Some(("endpoint_key", id)) if super::keys::is_key_id(id) => {
                Ok(Self::EndpointKey(id.to_owned()))
            }
            // The text is not repeated: it could hold a key instead of its id.
            _ => Err(AccessError::invalid(
                "a principal is \"owner\", \"plugin:<plugin id>\" or \"endpoint_key:<key id>\"",
            )),
        }
    }
}

impl Serialize for Principal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Principal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}
