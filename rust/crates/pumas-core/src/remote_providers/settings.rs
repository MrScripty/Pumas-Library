//! What the owner chose for one remote provider (ADR 0018 section 3).
//!
//! One JSON file per provider,
//! `<launcher data>/remote-providers/<id>/settings.json`. It never holds the
//! API key, which lives only in the secret store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::catalog::RemoteModel;
use super::pricing::{ModelPricing, Price, PriceOrigin};
use crate::connectors::settings::NoticeAcceptance;
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::plugins::remote_provider::RemoteProviderManifest;

pub const SETTINGS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderSettings {
    pub version: u32,
    pub enabled: bool,
    #[serde(default)]
    pub notice: Option<NoticeAcceptance>,
    /// Another origin of the same service, where the manifest allows one.
    #[serde(default)]
    pub base_url: Option<String>,
    /// The origin the saved key was entered for. The key is sent nowhere
    /// else, so choosing another gateway asks for a key again.
    #[serde(default)]
    pub credential_origin: Option<String>,
    #[serde(default)]
    pub refresh_interval_seconds: Option<u64>,
    /// The option chosen for each data control, by id.
    #[serde(default)]
    pub data_controls: BTreeMap<String, String>,
    /// By the provider's own model id.
    #[serde(default)]
    pub owner_prices: BTreeMap<String, OwnerPrice>,
    /// What the owner accepted about sharing this provider's models, by the
    /// connector they are shared through.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sharing_notices: BTreeMap<String, NoticeAcceptance>,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            enabled: false,
            notice: None,
            base_url: None,
            credential_origin: None,
            refresh_interval_seconds: None,
            data_controls: BTreeMap::new(),
            owner_prices: BTreeMap::new(),
            sharing_notices: BTreeMap::new(),
        }
    }
}

/// When an owner's price applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OwnerPriceMode {
    /// Always.
    Override,
    /// Only while the provider's own price cannot be read.
    Fallback,
}

/// A price the owner entered for one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OwnerPrice {
    pub mode: OwnerPriceMode,
    pub prices: Vec<Price>,
    /// RFC 3339.
    pub entered_at: String,
}

/// The price that applies to `model`: the provider's, or the owner's where
/// the owner said so.
pub(super) fn effective_pricing(
    model: &RemoteModel,
    owner: Option<&OwnerPrice>,
    currency: &str,
) -> Option<ModelPricing> {
    let current = model
        .pricing
        .as_ref()
        .is_some_and(|pricing| pricing.is_current(chrono::Utc::now()));
    match owner {
        Some(owner) if owner.mode == OwnerPriceMode::Override || !current => Some(ModelPricing {
            source: PriceOrigin::Owner,
            source_url: None,
            currency: currency.to_string(),
            observed_at: owner.entered_at.clone(),
            prices: owner.prices.clone(),
            unread: Vec::new(),
            unread_prices: Vec::new(),
            stale_reason: None,
        }),
        _ => model.pricing.clone(),
    }
}

const NOTICE_REVISION: u32 = 1;

/// What the owner accepts before a provider is contacted.
pub(super) fn notice_lines(manifest: &RemoteProviderManifest) -> Vec<String> {
    let name = &manifest.display_name;
    let mut lines = vec![
        format!(
            "Prompts, images and files sent to {name}'s models leave this machine and are \
             handled under {name}'s terms and privacy policy."
        ),
        format!("{name} sees your account and your API key."),
        "Pumas does not log the text of prompts or answers.".to_string(),
    ];
    lines.extend(manifest.remote.notice.iter().cloned());
    lines
}

/// Changes when the notice's text or links do, so the owner is asked again.
pub(super) fn notice_version(manifest: &RemoteProviderManifest) -> String {
    version_of(NOTICE_REVISION, manifest, &notice_lines(manifest))
}

pub(super) fn version_of(
    revision: u32,
    manifest: &RemoteProviderManifest,
    lines: &[String],
) -> String {
    let mut hasher = Sha256::new();
    for part in lines
        .iter()
        .chain([&manifest.remote.terms, &manifest.remote.privacy_policy])
    {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    let digest = hex::encode(hasher.finalize());
    format!("{revision}-{}", &digest[..12])
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

/// The saved settings, or the defaults when none are saved. A file that does
/// not decode is an error with its reason, never silently reset.
pub(super) fn load(dir: &Path) -> Result<ProviderSettings, String> {
    let path = settings_path(dir);
    let settings: ProviderSettings = atomic_read_json(&path)
        .map_err(|error| format!("this provider's settings cannot be read: {error}"))?
        .unwrap_or_default();
    if settings.version != SETTINGS_VERSION {
        return Err(format!(
            "the settings at {} are version {}; this Pumas reads version {SETTINGS_VERSION}",
            path.display(),
            settings.version
        ));
    }
    Ok(settings)
}

pub(super) fn save(dir: &Path, settings: &ProviderSettings) -> Result<(), String> {
    atomic_write_json(&settings_path(dir), settings, false)
        .map_err(|error| format!("this provider's settings cannot be saved: {error}"))
}
