//! Validated plugin identities (ADR 0014 section 6).
//!
//! `PluginId` is a plugin's persisted provider id and `PluginModeId` one of
//! its persisted provider modes. Both are strings, so a plugin added by a
//! manifest needs no Rust enum variant. The existing values serialize exactly
//! as [`RuntimeProviderId`] and [`RuntimeProviderMode`] do (`llama_cpp`,
//! `llama_cpp_router`, ...), so persisted runtime profiles and routes load
//! unchanged. The closed enums stay, deprecated, until phase 5.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

use crate::models::{RuntimeProviderId, RuntimeProviderMode};

/// Why a string is not a valid plugin or mode id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPluginId {
    what: &'static str,
    value: String,
}

impl fmt::Display for InvalidPluginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:?} must be 1 to 64 characters of lowercase ASCII letters, digits and '_', \
             starting with a letter",
            self.what, self.value
        )
    }
}

impl std::error::Error for InvalidPluginId {}

fn is_snake_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('a'..='z'))
        && value.len() <= 64
        && chars.all(|ch| matches!(ch, 'a'..='z' | '0'..='9' | '_'))
}

macro_rules! snake_id {
    ($(#[$doc:meta])* $name:ident, $what:literal, $legacy:ty) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Validates `value` as an id.
            pub fn parse(value: impl Into<String>) -> Result<Self, InvalidPluginId> {
                let value = value.into();
                if is_snake_id(&value) {
                    Ok(Self(value))
                } else {
                    Err(InvalidPluginId { what: $what, value })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Self::parse(value).map_err(serde::de::Error::custom)
            }
        }

        impl From<$legacy> for $name {
            fn from(value: $legacy) -> Self {
                // The enums serialize as a JSON string of the same snake_case
                // name; that string is the id.
                match serde_json::to_value(value) {
                    Ok(serde_json::Value::String(text)) => Self(text),
                    _ => unreachable!("a unit enum variant serializes as a string"),
                }
            }
        }

        impl TryFrom<&$name> for $legacy {
            type Error = String;

            /// The closed enum value of an id, when this Pumas has one.
            fn try_from(value: &$name) -> Result<Self, Self::Error> {
                serde_json::from_value(serde_json::Value::String(value.0.clone())).map_err(|_| {
                    format!(
                        "{} {:?} has no {} value in this Pumas",
                        $what,
                        value.0,
                        stringify!($legacy)
                    )
                })
            }
        }

        impl PartialEq<$legacy> for $name {
            fn eq(&self, other: &$legacy) -> bool {
                <$legacy>::try_from(self).is_ok_and(|value| value == *other)
            }
        }
    };
}

snake_id!(
    /// A plugin's persisted provider id (`[a-z][a-z0-9_]*`), such as
    /// `llama_cpp`. Replaces the closed [`RuntimeProviderId`].
    PluginId,
    "plugin id",
    RuntimeProviderId
);

snake_id!(
    /// A provider mode a plugin declares (`[a-z][a-z0-9_]*`), unique across
    /// plugins, such as `llama_cpp_router`. Replaces the closed
    /// [`RuntimeProviderMode`].
    PluginModeId,
    "plugin mode id",
    RuntimeProviderMode
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_provider_ids_serialize_exactly_as_the_enums() {
        for provider in [
            RuntimeProviderId::Torch,
            RuntimeProviderId::Ollama,
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderId::OnnxRuntime,
            RuntimeProviderId::Basalt,
            RuntimeProviderId::TrellisCpp,
            RuntimeProviderId::SdCpp,
            RuntimeProviderId::Strata,
            RuntimeProviderId::Vllm,
            RuntimeProviderId::Sglang,
        ] {
            let id = PluginId::from(provider);
            assert_eq!(
                serde_json::to_value(&id).unwrap(),
                serde_json::to_value(provider).unwrap()
            );
            assert_eq!(RuntimeProviderId::try_from(&id).unwrap(), provider);
            let decoded: PluginId =
                serde_json::from_value(serde_json::to_value(provider).unwrap()).unwrap();
            assert_eq!(decoded, provider);
        }
    }

    #[test]
    fn existing_modes_serialize_exactly_as_the_enums() {
        for mode in [
            RuntimeProviderMode::TorchServe,
            RuntimeProviderMode::OllamaServe,
            RuntimeProviderMode::LlamaCppRouter,
            RuntimeProviderMode::LlamaCppDedicated,
            RuntimeProviderMode::OnnxServe,
            RuntimeProviderMode::BasaltServe,
            RuntimeProviderMode::TrellisServe,
            RuntimeProviderMode::SdServe,
            RuntimeProviderMode::StrataServe,
            RuntimeProviderMode::VllmServe,
            RuntimeProviderMode::SglangServe,
        ] {
            let id = PluginModeId::from(mode);
            assert_eq!(
                serde_json::to_value(&id).unwrap(),
                serde_json::to_value(mode).unwrap()
            );
            assert_eq!(RuntimeProviderMode::try_from(&id).unwrap(), mode);
        }
    }

    #[test]
    fn a_new_plugin_id_is_valid_without_an_enum_value() {
        let id = PluginId::parse("mlx").unwrap();
        let error = RuntimeProviderId::try_from(&id).unwrap_err();
        assert!(error.contains("mlx"), "{error}");
    }

    #[test]
    fn malformed_ids_are_rejected_with_the_rule() {
        for bad in ["", "Llama", "llama-cpp", "1abc", "a b", &"x".repeat(65)] {
            let error = PluginId::parse(bad).unwrap_err().to_string();
            assert!(error.contains("lowercase ASCII"), "{error}");
            assert!(serde_json::from_value::<PluginModeId>(serde_json::json!(bad)).is_err());
        }
    }
}
