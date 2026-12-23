//! `get_connectors`: each connector plugin's descriptor (ADR 0017).
//!
//! A read-only projection of the connector manifests the registry accepted,
//! with the privacy notice to accept and, when the supervisor runs, each
//! connector's install, enrolment and policy state (`status`). It carries no
//! secret values.

use pumas_library::plugins::connector::{ConnectorEndpoint, ConnectorManifest, SecretPersistence};
use pumas_library::plugins::manifest::{
    host_variant, Qualification, ReleaseSourceKind, Variant, VariantArch, VariantOs,
};
use pumas_library::plugins::PluginRegistry;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorsOutcome {
    success: bool,
    /// Accepted connectors in registry order.
    connectors: Vec<ConnectorDescriptor>,
}

impl ConnectorsOutcome {
    /// The descriptors alone (the contract fixtures).
    #[cfg_attr(not(any(test, feature = "export-contract")), allow(dead_code))]
    pub(crate) fn from_registry(registry: &PluginRegistry) -> Self {
        Self::with_status(registry, |_| None)
    }

    /// The descriptors with each connector's supervisor status.
    pub(crate) fn with_status(
        registry: &PluginRegistry,
        status: impl Fn(&str) -> Option<super::ConnectorStatus>,
    ) -> Self {
        Self {
            success: true,
            connectors: registry
                .connectors()
                .map(|manifest| {
                    let mut descriptor = ConnectorDescriptor::from_manifest(manifest);
                    descriptor.status = status(&manifest.id);
                    descriptor
                })
                .collect(),
        }
    }
}

/// One connector plugin, as the desktop may present it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorDescriptor {
    id: String,
    display_name: String,
    description: String,
    /// The connector's mark: an image file the desktop ships, such as
    /// `community-tokens-icon.png`. Absent: the desktop draws a monogram.
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    /// The mark for a dark background. Absent: `image` on both themes.
    #[serde(skip_serializing_if = "Option::is_none")]
    image_dark: Option<String>,
    /// One line crediting the mark's owner and licence, shown with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    image_credit: Option<String>,
    license: ConnectorLicense,
    network: ConnectorNetwork,
    /// Every endpoint the connector relays, each offered or not with why.
    endpoints: Vec<ConnectorEndpointOffer>,
    controls: ConnectorControls,
    /// The secrets the connector needs, by id. Never their values.
    secrets: Vec<ConnectorSecretDescriptor>,
    sources: Vec<ConnectorSource>,
    variants: Vec<ConnectorVariant>,
    /// Whether this host can run the connector, and why not.
    host: ConnectorHostQualification,
    /// The privacy notice the owner accepts before enrolment or sharing.
    notice: ConnectorNotice,
    /// Install, enrolment, policy and run state; absent before the
    /// connector supervisor has started.
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<super::ConnectorStatus>,
}

/// The notice's version and what the network's operator receives. The
/// wording is the frontend's; the backend owns the version and the facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorNotice {
    /// Pass this to `accept_connector_notice`.
    version: String,
    discloses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorLicense {
    /// SPDX expression, such as `AGPL-3.0-only`.
    spdx: String,
    /// Where the license and source are published.
    source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorNetwork {
    id: String,
    display_name: String,
    homepage: String,
    /// The network's page that issues the one-time code
    /// `start_connector_enrollment` takes. Absent: the network names none.
    #[serde(skip_serializing_if = "Option::is_none")]
    enroll_url: Option<String>,
    /// What the network calls that code. Absent: use generic wording.
    #[serde(skip_serializing_if = "Option::is_none")]
    enroll_code_label: Option<String>,
    /// Short steps, in order, from getting that code to confirming the
    /// enrolment. Empty when the network gives none.
    enroll_steps: Vec<String>,
    default_server: String,
    /// Whether the user may name another gateway.
    server_override: bool,
    /// What the network's operator receives from this machine.
    discloses: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorEndpointName {
    Chat,
    Images,
    Speech,
    Transcriptions,
    Videos,
    /// A value this build's contract does not name yet (never produced by
    /// the manifests this build ships).
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorEndpointOffer {
    endpoint: ConnectorEndpointName,
    /// The OpenAI-style path, such as `/v1/chat/completions`.
    path: String,
    /// Whether Pumas offers this endpoint for sharing.
    offered: bool,
    /// Why it is not offered. Present exactly when `offered` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// The connector's typed controls with their defaults. An absent control is
/// one the connector does not declare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorControls {
    #[serde(skip_serializing_if = "Option::is_none")]
    concurrency: Option<ConnectorConcurrencyControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_tools: Option<ConnectorSwitchControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vouched_only: Option<ConnectorSwitchControl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorConcurrencyControl {
    /// The most concurrent calls the connector accepts.
    max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorSwitchControl {
    /// Whether the switch starts on.
    default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorSecretPersistence {
    /// Kept in the OS keychain secret store.
    Keychain,
    /// Generated for each launch and never stored.
    PerLaunch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorSecretDescriptor {
    id: String,
    persistence: ConnectorSecretPersistence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorSourceKind {
    /// Built from a declared repository ref on the user's machine.
    Development,
    /// A published, digest-verified release.
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorSource {
    id: String,
    kind: ConnectorSourceKind,
    /// `owner/name` on github.com.
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// The branch or tag a development source is built from.
    #[serde(skip_serializing_if = "Option::is_none")]
    git_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorQualification {
    Qualified,
    Planned,
    OutOfScope,
    /// A value this build's contract does not name yet (never produced by
    /// the manifests this build ships).
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorOs {
    Linux,
    Windows,
    Macos,
    /// A value this build's contract does not name yet (never produced by
    /// the manifests this build ships).
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorArch {
    X86_64,
    Aarch64,
    /// A value this build's contract does not name yet (never produced by
    /// the manifests this build ships).
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorVariant {
    id: String,
    os: ConnectorOs,
    /// Absent: every architecture Pumas supports on `os`.
    #[serde(skip_serializing_if = "Option::is_none")]
    arch: Option<ConnectorArch>,
    qualification: ConnectorQualification,
    /// Why a planned or out-of-scope variant is not offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// The id of the evidence record a qualified variant rests on.
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<String>,
    /// The release source the variant installs from.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// The release asset a release variant installs (upstream's file name
    /// for its platform).
    #[serde(skip_serializing_if = "Option::is_none")]
    asset: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorHostQualification {
    /// The variant that targets this host, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    variant: Option<String>,
    qualified: bool,
    /// Why this host is not qualified. Present exactly when `qualified` is
    /// false.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl ConnectorDescriptor {
    fn from_manifest(manifest: &ConnectorManifest) -> Self {
        let connector = &manifest.connector;
        let controls = &connector.controls;
        let switch = |control: &Option<_>| {
            control.as_ref().map(
                |control: &pumas_library::plugins::connector::BooleanControl| {
                    ConnectorSwitchControl {
                        default: control.default,
                    }
                },
            )
        };
        Self {
            id: manifest.id.clone(),
            display_name: manifest.display_name.clone(),
            description: manifest.description.clone(),
            image: manifest
                .presentation
                .as_ref()
                .and_then(|presentation| presentation.image.clone()),
            image_dark: manifest
                .presentation
                .as_ref()
                .and_then(|presentation| presentation.image_dark.clone()),
            image_credit: manifest
                .presentation
                .as_ref()
                .and_then(|presentation| presentation.credit.clone()),
            license: ConnectorLicense {
                spdx: manifest.license.spdx.clone(),
                source: manifest.license.source.clone(),
            },
            network: ConnectorNetwork {
                id: connector.network.id.clone(),
                display_name: connector.network.display_name.clone(),
                homepage: connector.network.homepage.clone(),
                enroll_url: connector.network.enroll_url.clone(),
                enroll_code_label: connector.network.enroll_code_label.clone(),
                enroll_steps: connector.network.enroll_steps.clone().unwrap_or_default(),
                default_server: connector.network.default_server.clone(),
                server_override: connector.network.server_override,
                discloses: connector.network.discloses.clone(),
            },
            endpoints: connector
                .endpoints
                .iter()
                .map(|endpoint| {
                    let offer = endpoint.offer();
                    ConnectorEndpointOffer {
                        endpoint: endpoint_name(*endpoint),
                        path: endpoint.path().to_string(),
                        offered: offer.is_ok(),
                        reason: offer.err(),
                    }
                })
                .collect(),
            controls: ConnectorControls {
                concurrency: controls
                    .concurrency
                    .as_ref()
                    .map(|control| ConnectorConcurrencyControl { max: control.max }),
                allow_tools: switch(&controls.allow_tools),
                vouched_only: switch(&controls.vouched_only),
            },
            secrets: connector
                .secrets
                .iter()
                .map(|secret| ConnectorSecretDescriptor {
                    id: secret.id.clone(),
                    persistence: match secret.persistence {
                        SecretPersistence::PerLaunch => ConnectorSecretPersistence::PerLaunch,
                        // A persistence this build does not know is kept
                        // as the stricter one.
                        _ => ConnectorSecretPersistence::Keychain,
                    },
                })
                .collect(),
            sources: manifest
                .release
                .sources
                .iter()
                .map(|source| ConnectorSource {
                    id: source.id.clone(),
                    kind: if source.kind == ReleaseSourceKind::GitSource {
                        ConnectorSourceKind::Development
                    } else {
                        ConnectorSourceKind::Release
                    },
                    repo: source.repo.clone(),
                    git_ref: source.git_ref.clone(),
                })
                .collect(),
            variants: manifest.variants.iter().map(variant).collect(),
            host: host_qualification(&manifest.variants),
            notice: ConnectorNotice {
                version: pumas_library::connectors::notice_version(&connector.network.discloses),
                discloses: connector.network.discloses.clone(),
            },
            status: None,
        }
    }
}

fn endpoint_name(endpoint: ConnectorEndpoint) -> ConnectorEndpointName {
    match endpoint {
        ConnectorEndpoint::Chat => ConnectorEndpointName::Chat,
        ConnectorEndpoint::Images => ConnectorEndpointName::Images,
        ConnectorEndpoint::Speech => ConnectorEndpointName::Speech,
        ConnectorEndpoint::Transcriptions => ConnectorEndpointName::Transcriptions,
        ConnectorEndpoint::Videos => ConnectorEndpointName::Videos,
        _ => ConnectorEndpointName::Unknown,
    }
}

fn variant(variant: &Variant) -> ConnectorVariant {
    ConnectorVariant {
        id: variant.id.clone(),
        os: match variant.os {
            VariantOs::Linux => ConnectorOs::Linux,
            VariantOs::Windows => ConnectorOs::Windows,
            VariantOs::Macos => ConnectorOs::Macos,
            _ => ConnectorOs::Unknown,
        },
        arch: variant.arch.map(|arch| match arch {
            VariantArch::X86_64 => ConnectorArch::X86_64,
            VariantArch::Aarch64 => ConnectorArch::Aarch64,
            _ => ConnectorArch::Unknown,
        }),
        qualification: qualification(variant.qualification),
        reason: variant.reason.clone(),
        evidence: variant.evidence.clone(),
        source: variant.source.clone(),
        asset: variant.asset.clone(),
    }
}

fn qualification(qualification: Qualification) -> ConnectorQualification {
    match qualification {
        Qualification::Qualified => ConnectorQualification::Qualified,
        Qualification::Planned => ConnectorQualification::Planned,
        Qualification::OutOfScope => ConnectorQualification::OutOfScope,
        _ => ConnectorQualification::Unknown,
    }
}

fn host_qualification(variants: &[Variant]) -> ConnectorHostQualification {
    match host_variant(variants) {
        None => ConnectorHostQualification {
            variant: None,
            qualified: false,
            reason: Some(format!(
                "no variant targets this host ({} {})",
                std::env::consts::OS,
                std::env::consts::ARCH
            )),
        },
        Some(variant) if variant.qualification == Qualification::Qualified => {
            ConnectorHostQualification {
                variant: Some(variant.id.clone()),
                qualified: true,
                reason: None,
            }
        }
        Some(variant) => ConnectorHostQualification {
            variant: Some(variant.id.clone()),
            qualified: false,
            reason: Some(
                variant
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("variant {} is not qualified", variant.id)),
            ),
        },
    }
}

#[cfg(all(test, feature = "inference-plugins"))]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_connector_projects_its_descriptor_without_secret_values() {
        let outcome = ConnectorsOutcome::from_registry(&crate::plugins::registry());
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(value["success"], true);
        let connectors = value["connectors"].as_array().unwrap();
        assert_eq!(connectors.len(), 1);
        let ct = &connectors[0];
        assert_eq!(ct["id"], "community-tokens");
        assert_eq!(ct["license"]["spdx"], "AGPL-3.0-only");
        assert_eq!(ct["image"], "community-tokens-icon.png");
        assert!(ct.get("image_dark").is_none(), "{ct}");
        assert_eq!(
            ct["image_credit"],
            "Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND 4.0"
        );
        assert_eq!(
            ct["network"]["default_server"],
            "https://communitytokens.org"
        );
        assert_eq!(ct["network"]["server_override"], true);
        assert_eq!(
            ct["network"]["enroll_url"],
            "https://communitytokens.org/#share-your-computer"
        );
        assert_eq!(ct["network"]["enroll_code_label"], "Enrolment code");
        assert_eq!(ct["network"]["enroll_steps"].as_array().unwrap().len(), 4);

        let endpoints = ct["endpoints"].as_array().unwrap();
        let find = |name: &str| {
            endpoints
                .iter()
                .find(|endpoint| endpoint["endpoint"] == name)
                .unwrap()
        };
        assert_eq!(find("chat")["offered"], true);
        assert!(find("chat").get("reason").is_none());
        assert_eq!(find("videos")["offered"], false);
        assert!(find("videos")["reason"]
            .as_str()
            .unwrap()
            .contains("shared video is not offered"));
        for endpoint in endpoints {
            assert_eq!(
                endpoint["offered"] == false,
                endpoint.get("reason").is_some(),
                "{endpoint}"
            );
        }

        assert_eq!(
            ct["controls"],
            serde_json::json!({"concurrency": {"max": 2},
                               "allow_tools": {"default": false},
                               "vouched_only": {"default": true}})
        );
        assert_eq!(
            ct["secrets"],
            serde_json::json!([{"id": "box_token", "persistence": "keychain"},
                               {"id": "engine_key", "persistence": "per_launch"}])
        );
        assert_eq!(
            ct["sources"],
            serde_json::json!([{"id": "upstream-main", "kind": "development",
                                "repo": "economyofwisdom/communitytokens.org",
                                "git_ref": "main"},
                               {"id": "upstream-release", "kind": "release",
                                "repo": "economyofwisdom/communitytokens.org"}])
        );
        let variants = ct["variants"].as_array().unwrap();
        assert_eq!(variants.len(), 6);
        assert_eq!(variants[0]["asset"], "ct-agent-linux-amd64");
        assert!(variants[1].get("asset").is_none());
        let host = &ct["host"];
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(
                host,
                &serde_json::json!({"variant": "linux-x86_64", "qualified": true})
            );
        } else {
            assert_eq!(host["qualified"], false);
            assert!(host["reason"].is_string());
        }
    }

    #[test]
    fn a_network_without_enrolment_guidance_projects_none() {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../launcher-data/plugins/community-tokens.json"
        ))
        .unwrap();
        let network = value["connector"]["network"].as_object_mut().unwrap();
        for field in ["enrollUrl", "enrollCodeLabel", "enrollSteps"] {
            network.remove(field);
        }
        let manifest = pumas_library::plugins::manifest::PluginManifest::decode(
            "community-tokens.json",
            &value.to_string(),
        )
        .unwrap();
        let descriptor = ConnectorDescriptor::from_manifest(manifest.as_connector().unwrap());
        let network = &serde_json::to_value(&descriptor).unwrap()["network"];
        assert!(network.get("enroll_url").is_none(), "{network}");
        assert!(network.get("enroll_code_label").is_none(), "{network}");
        assert_eq!(network["enroll_steps"], serde_json::json!([]));
        assert_eq!(network["homepage"], "https://communitytokens.org");
    }
}
