//! Remote providers over JSON-RPC (ADR 0018 section 4): the owner's view of
//! each cloud provider and its catalog, and the owner's changes. No answer
//! ever holds an API key.

use crate::public_text::public_reason;
use pumas_library::remote_providers::{
    CredentialChange, OwnerPriceInput, RemoteCatalogView, RemoteProviderChange, RemoteProviderView,
};
use pumas_library::secret_store::Secret;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// `get_remote_providers`, and each `/events/remote-provider-updates` event:
/// every provider's settings and state, in registry order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoteProvidersOutcome {
    success: bool,
    providers: Vec<RemoteProviderView>,
}

impl RemoteProvidersOutcome {
    pub(crate) fn new(providers: Vec<RemoteProviderView>) -> Self {
        Self {
            success: true,
            providers,
        }
    }
}

/// Names one provider: `get_remote_catalog`, `refresh_remote_catalog`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteProviderIdParams {
    pub(crate) provider_id: String,
}

/// The answer of `set_remote_provider` and `refresh_remote_catalog`. A
/// refusal has `success` false and its `reason`, and changed nothing the
/// owner asked for. A refresh that reached no provider is not a refusal: the
/// provider's `status` says what happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoteProviderOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<RemoteProviderView>,
}

impl From<Result<RemoteProviderView, String>> for RemoteProviderOutcome {
    fn from(result: Result<RemoteProviderView, String>) -> Self {
        Self {
            success: result.is_ok(),
            reason: result.as_ref().err().map(|reason| public_reason(reason)),
            provider: result.ok(),
        }
    }
}

/// `get_remote_catalog`: every model of an enabled provider with the price
/// that applies, or a refusal with its reason.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoteCatalogOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog: Option<RemoteCatalogView>,
}

impl From<Result<RemoteCatalogView, String>> for RemoteCatalogOutcome {
    fn from(result: Result<RemoteCatalogView, String>) -> Self {
        Self {
            success: result.is_ok(),
            reason: result.as_ref().err().map(|reason| public_reason(reason)),
            catalog: result.ok(),
        }
    }
}

/// An API key in a request. A value that does not decode is not repeated in
/// the error, as serde would.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "export-contract", schemars(transparent, inline))]
pub(crate) struct ApiKeyParam(
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))] Secret,
);

impl std::fmt::Debug for ApiKeyParam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKeyParam(..)")
    }
}

impl<'de> Deserialize<'de> for ApiKeyParam {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(deserializer) {
            Ok(serde_json::Value::String(key)) => Ok(Self(key.into())),
            _ => Err(serde::de::Error::custom("api_key must be a string")),
        }
    }
}

/// Keeps `null` (go back to the default) apart from an absent field.
fn given<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Refuses `null` in a field that has no default to go back to, instead of
/// taking it for an absent one.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `set_remote_provider`: the owner's changes to one provider, applied
/// together or not at all. Absent fields stay as they are. `null` puts
/// `base_url`, `refresh_interval_seconds` or an entry of `data_controls` back
/// to its default and removes an entry of `owner_prices`; elsewhere it is
/// refused.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetRemoteProviderParams {
    pub(crate) provider_id: String,
    #[serde(default, deserialize_with = "not_null")]
    #[cfg_attr(feature = "export-contract", schemars(with = "bool"))]
    enabled: Option<bool>,
    /// The notice version shown to the owner, who accepts it.
    #[serde(default, deserialize_with = "not_null")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    accept_notice: Option<String>,
    /// A new API key, saved in the OS keychain for the provider's origin.
    #[serde(default, deserialize_with = "not_null")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    api_key: Option<ApiKeyParam>,
    /// Remove the saved API key.
    #[serde(default)]
    remove_api_key: bool,
    /// Another origin of the same service, where the provider allows one.
    #[serde(default, deserialize_with = "given")]
    #[cfg_attr(feature = "export-contract", schemars(with = "Option<String>"))]
    base_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    #[cfg_attr(feature = "export-contract", schemars(with = "Option<u64>"))]
    refresh_interval_seconds: Option<Option<u64>>,
    /// The option chosen for each data control, by control id.
    #[serde(default)]
    data_controls: BTreeMap<String, Option<String>>,
    /// The owner's own prices, by the provider's model id; `null` removes one.
    #[serde(default)]
    owner_prices: BTreeMap<String, Option<OwnerPriceInput>>,
    /// The owner accepts what sharing the provider's models through a
    /// connector means.
    #[serde(default, deserialize_with = "not_null")]
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "AcceptSharingNoticeParam")
    )]
    pub(crate) accept_sharing_notice: Option<AcceptSharingNoticeParam>,
}

/// The connector, and the version of the notice shown to the owner.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct AcceptSharingNoticeParam {
    pub(crate) connector_id: String,
    pub(crate) version: String,
}

impl SetRemoteProviderParams {
    pub(crate) fn into_change(self) -> Result<RemoteProviderChange, String> {
        let credential = match (self.api_key, self.remove_api_key) {
            (Some(_), true) => {
                return Err("send either api_key or remove_api_key, not both".to_string())
            }
            (Some(ApiKeyParam(key)), false) => Some(CredentialChange::Save(key)),
            (None, true) => Some(CredentialChange::Remove),
            (None, false) => None,
        };
        Ok(RemoteProviderChange {
            enabled: self.enabled,
            accept_notice: self.accept_notice,
            credential,
            base_url: self.base_url,
            refresh_interval_seconds: self.refresh_interval_seconds,
            data_controls: self.data_controls,
            owner_prices: self.owner_prices,
            accept_sharing_notice: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(params: serde_json::Value) -> Result<SetRemoteProviderParams, String> {
        serde_json::from_value(params).map_err(|error| error.to_string())
    }

    #[test]
    fn null_and_absent_settings_differ() {
        let absent = decode(json!({"provider_id": "openai"}))
            .unwrap()
            .into_change()
            .unwrap();
        assert_eq!(absent.base_url, None);
        assert_eq!(absent.refresh_interval_seconds, None);
        assert!(absent.credential.is_none());
        let reset = decode(json!({
            "provider_id": "openai", "base_url": null, "refresh_interval_seconds": null,
            "data_controls": {"a": null}, "owner_prices": {"m": null},
        }))
        .unwrap()
        .into_change()
        .unwrap();
        assert_eq!(reset.base_url, Some(None));
        assert_eq!(reset.refresh_interval_seconds, Some(None));
        assert_eq!(reset.data_controls["a"], None);
        assert_eq!(reset.owner_prices["m"], None);
        // `null` for a key is no way to remove it, and is not taken for one.
        for field in ["enabled", "accept_notice", "api_key"] {
            assert!(
                decode(json!({"provider_id": "openai", field: null})).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn a_key_is_repeated_in_no_error_and_no_debug_text() {
        const KEY: &str = "fixture-key-4711";
        for wrong in [json!([KEY]), json!({"key": KEY}), json!(4711)] {
            let error = decode(json!({"provider_id": "openai", "api_key": wrong})).unwrap_err();
            assert!(!error.contains("4711"), "{error}");
        }
        let params = decode(json!({"provider_id": "openai", "api_key": KEY})).unwrap();
        assert!(!format!("{params:?}").contains(KEY));
        assert!(matches!(
            params.into_change().unwrap().credential,
            Some(CredentialChange::Save(key)) if key.expose() == KEY
        ));
        let both = decode(json!({"provider_id": "a", "api_key": KEY, "remove_api_key": true}));
        assert!(!both.unwrap().into_change().unwrap_err().contains(KEY));
    }
}
