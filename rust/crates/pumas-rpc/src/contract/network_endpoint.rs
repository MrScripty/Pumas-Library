//! Network access to the model endpoint (ADR 0020), for the desktop.
//!
//! Every answer has `success`, the `reason` of a refused change, and the
//! state after it. A private key is only ever sent in, never out.

use pumas_library::secret_store::Secret;
use serde::{Deserialize, Serialize};

/// Who can reach an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "NetworkReach"))]
pub(crate) enum Reach {
    /// Programs on this computer.
    ThisComputer,
    /// Containers on this computer.
    Containers,
    /// The devices of a local network.
    LocalNetwork,
    /// The devices of a VPN.
    Vpn,
    /// Possibly anyone on the internet.
    Internet,
}

/// How requests travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "NetworkEncryption"))]
pub(crate) enum Encryption {
    Tls,
    /// Plain HTTP: only where requests cannot leave this computer.
    None,
}

/// Who made a certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(
    feature = "export-contract",
    schemars(rename = "NetworkCertificateSource")
)]
pub(crate) enum CertificateSource {
    /// Pumas made it.
    Pumas,
    /// The owner supplied it.
    Supplied,
}

/// The answer of each network access method.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkEndpointOutcome {
    pub(crate) success: bool,
    /// Why the change was refused; nothing changed then.
    pub(crate) reason: Option<String>,
    pub(crate) status: NetworkEndpointStatus,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkEndpointStatus {
    /// Whether network access is turned on.
    pub(crate) enabled: bool,
    /// Whether it answers now.
    pub(crate) listening: bool,
    /// Why it does not answer though it is on, or cannot be turned on.
    pub(crate) problem: Option<String>,
    /// Set by the command line of this run: it cannot be changed here.
    pub(crate) set_by_flags: bool,
    /// What was chosen; null before the first choice.
    pub(crate) settings: Option<NetworkEndpointSettings>,
    /// What clients use, with the chosen settings.
    pub(crate) base_url: Option<String>,
    /// The addresses that can be chosen.
    pub(crate) addresses: Vec<NetworkAddress>,
    pub(crate) certificate: Option<NetworkCertificate>,
    /// Why encrypted access is not possible on this computer now.
    pub(crate) encryption_unavailable: Option<String>,
    /// What to know about the firewall, for the chosen address.
    pub(crate) firewall: Option<NetworkFirewallAdvice>,
    /// Commands to try the endpoint with, for the chosen settings.
    pub(crate) examples: Vec<NetworkExample>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkEndpointSettings {
    pub(crate) interface: String,
    pub(crate) address: String,
    pub(crate) port: u16,
    pub(crate) encryption: Encryption,
    /// Names besides the address that clients use for this computer.
    pub(crate) host_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkAddress {
    pub(crate) interface: String,
    pub(crate) address: String,
    pub(crate) reach: Reach,
    /// Who can connect, in plain words.
    pub(crate) who_can_connect: String,
    /// Why requests to it must be encrypted; null where plain HTTP can be
    /// chosen.
    pub(crate) plain_http_refusal: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkCertificate {
    pub(crate) source: CertificateSource,
    /// SHA-256 of the certificate, as `AB:CD:…`.
    pub(crate) fingerprint_sha256: String,
    /// The certificate itself, which clients are told to trust.
    pub(crate) pem: String,
    /// RFC 3339.
    pub(crate) expires_at: String,
    /// The hosts it is for.
    pub(crate) hosts: Vec<String>,
    /// Why clients will not accept it, when they will not.
    pub(crate) problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkFirewallAdvice {
    /// What the system may ask or block.
    pub(crate) note: String,
    /// How to see whether it does.
    pub(crate) check: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct NetworkExample {
    pub(crate) title: String,
    pub(crate) command: String,
}

/// `set_network_endpoint`. Without the address, port and the rest, the saved
/// ones are used.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetNetworkEndpointParams {
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) settings: Option<NetworkEndpointSettingsInput>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkEndpointSettingsInput {
    pub(crate) interface: String,
    pub(crate) address: String,
    /// 1 to 65535. A port in use is refused; no other is taken instead.
    pub(crate) port: u16,
    pub(crate) encryption: Encryption,
    #[serde(default)]
    pub(crate) host_names: Vec<String>,
}

/// `use_network_certificate`: PEM text of a certificate, its chain after it,
/// and of its private key.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct UseNetworkCertificateParams {
    pub(crate) certificate_pem: String,
    /// Saved in the OS keychain only.
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    pub(crate) private_key_pem: PrivateKeyParam,
}

/// Never printed.
#[derive(Debug)]
pub(crate) struct PrivateKeyParam(pub(crate) Secret);

impl<'de> Deserialize<'de> for PrivateKeyParam {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The error of a value of another type would quote it.
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(text) => Ok(Self(Secret::new(text))),
            _ => Err(serde::de::Error::custom("private_key_pem must be text")),
        }
    }
}
