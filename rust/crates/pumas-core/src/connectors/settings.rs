//! A connector's persisted settings and usage totals (ADR 0017 sections 3
//! and 5).
//!
//! One JSON file per connector, `<launcher data>/connectors/<id>/settings.json`.
//! It holds the owner's decisions (the accepted notice, the picked models,
//! allowed endpoints and controls), the enrolment's public facts (server,
//! box, keychain account) and usage totals as counts. It never holds a
//! secret: the box token lives only in the secret store. The sharing switch
//! is not kept: sharing never starts by itself when Pumas starts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The version of the settings file's shape.
pub const SETTINGS_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorSettings {
    pub version: u32,
    /// The notice the owner accepted; `None` until then.
    #[serde(default)]
    pub notice: Option<NoticeAcceptance>,
    /// This session's sharing switch. It is never saved, and a value an
    /// older Pumas saved is dropped at load: after a restart sharing stays
    /// off until the owner turns it on.
    #[serde(default, skip_serializing)]
    pub sharing: bool,
    /// The models the owner picked, by library model id, with the name the
    /// network sees.
    #[serde(default)]
    pub picked_models: Vec<PickedModel>,
    /// Endpoint names the owner allows (`chat`, `images`, ...).
    #[serde(default)]
    pub allowed_endpoints: Vec<String>,
    #[serde(default)]
    pub controls: ControlSettings,
    #[serde(default)]
    pub enrolment: Option<Enrolment>,
    #[serde(default)]
    pub usage: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticeAcceptance {
    pub version: String,
    /// RFC 3339.
    pub accepted_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickedModel {
    /// The library model id.
    pub model_id: String,
    /// The name the network sees.
    pub alias: String,
}

/// The owner's control choices. `None` takes the manifest's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlSettings {
    #[serde(default)]
    pub allow_tools: Option<bool>,
    #[serde(default)]
    pub vouched_only: Option<bool>,
}

/// An enrolment's public facts. The token is in the secret store under
/// `account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrolment {
    pub server: String,
    pub box_name: String,
    /// The secret store account of the box token.
    pub account: String,
    pub enrolled_at: String,
}

/// Usage totals of one enrolment, as counts only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageTotals {
    /// Shared calls that reached Pumas, by `<endpoint>:<outcome>`.
    #[serde(default)]
    pub calls: BTreeMap<String, u64>,
    /// Calls the connector refused before Pumas saw them, by endpoint.
    #[serde(default)]
    pub refused_by_connector: BTreeMap<String, u64>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
}

impl UsageTotals {
    pub fn add(&mut self, other: &UsageTotals) {
        for (key, count) in &other.calls {
            *self.calls.entry(key.clone()).or_default() += count;
        }
        for (key, count) in &other.refused_by_connector {
            *self.refused_by_connector.entry(key.clone()).or_default() += count;
        }
        self.tokens_in = self.tokens_in.saturating_add(other.tokens_in);
        self.tokens_out = self.tokens_out.saturating_add(other.tokens_out);
    }

    /// What `self` counted since `earlier`, an earlier reading of the same
    /// counters (which only grow): each count less its earlier value, with
    /// counts that did not change left out.
    pub fn since(&self, earlier: &UsageTotals) -> UsageTotals {
        fn grown(
            now: &BTreeMap<String, u64>,
            then: &BTreeMap<String, u64>,
        ) -> BTreeMap<String, u64> {
            now.iter()
                .filter_map(|(key, count)| {
                    let grown = count.saturating_sub(then.get(key).copied().unwrap_or(0));
                    (grown > 0).then(|| (key.clone(), grown))
                })
                .collect()
        }
        UsageTotals {
            calls: grown(&self.calls, &earlier.calls),
            refused_by_connector: grown(&self.refused_by_connector, &earlier.refused_by_connector),
            tokens_in: self.tokens_in.saturating_sub(earlier.tokens_in),
            tokens_out: self.tokens_out.saturating_sub(earlier.tokens_out),
        }
    }

    /// Whether nothing is counted.
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
            && self.refused_by_connector.is_empty()
            && self.tokens_in == 0
            && self.tokens_out == 0
    }
}

/// Where a connector's settings live.
pub fn settings_path(connector_dir: &Path) -> PathBuf {
    connector_dir.join("settings.json")
}

/// The saved settings, or the defaults when none are saved. A file that does
/// not decode is an error with its reason, never silently reset.
pub fn load(connector_dir: &Path) -> Result<ConnectorSettings, String> {
    let path = settings_path(connector_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let settings: ConnectorSettings = serde_json::from_slice(&bytes).map_err(|error| {
                format!(
                    "the connector settings at {} do not decode: {error}",
                    path.display()
                )
            })?;
            if settings.version != SETTINGS_VERSION {
                return Err(format!(
                    "the connector settings at {} are version {}; this Pumas reads version {SETTINGS_VERSION}",
                    path.display(),
                    settings.version
                ));
            }
            Ok(ConnectorSettings {
                sharing: false,
                ..settings
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ConnectorSettings {
            version: SETTINGS_VERSION,
            ..Default::default()
        }),
        Err(error) => Err(format!(
            "the connector settings at {} cannot be read: {error}",
            path.display()
        )),
    }
}

/// Save `settings` atomically (a temporary file renamed over the old one).
pub fn save(connector_dir: &Path, settings: &ConnectorSettings) -> Result<(), String> {
    std::fs::create_dir_all(connector_dir)
        .map_err(|error| format!("{} cannot be created: {error}", connector_dir.display()))?;
    let path = settings_path(connector_dir);
    let temporary = connector_dir.join("settings.json.tmp");
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("the connector settings do not encode: {error}"))?;
    std::fs::write(&temporary, bytes)
        .and_then(|()| std::fs::rename(&temporary, &path))
        .map_err(|error| format!("the connector settings cannot be saved: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_default_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = load(dir.path()).unwrap();
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert!(!settings.sharing);
        settings.picked_models.push(PickedModel {
            model_id: "llm/qwen".into(),
            alias: "qwen".into(),
        });
        settings.usage.calls.insert("chat:completed".into(), 2);
        save(dir.path(), &settings).unwrap();
        assert_eq!(load(dir.path()).unwrap(), settings);
    }

    #[test]
    fn usage_since_an_earlier_reading_is_what_grew_and_adds_back_to_the_whole() {
        let mut earlier = UsageTotals::default();
        earlier.calls.insert("chat:completed".into(), 2);
        earlier.calls.insert("chat:refused".into(), 1);
        earlier.tokens_in = 10;
        earlier.tokens_out = 40;
        let mut now = earlier.clone();
        *now.calls.get_mut("chat:completed").unwrap() += 3;
        now.calls.insert("images:completed".into(), 1);
        now.refused_by_connector.insert("chat".into(), 2);
        now.tokens_in = 25;
        now.tokens_out = 90;
        let grown = now.since(&earlier);
        assert_eq!(
            grown.calls,
            BTreeMap::from([
                ("chat:completed".to_owned(), 3),
                ("images:completed".to_owned(), 1)
            ])
        );
        assert_eq!(
            grown.refused_by_connector,
            BTreeMap::from([("chat".to_owned(), 2)])
        );
        assert_eq!((grown.tokens_in, grown.tokens_out), (15, 50));
        let mut whole = earlier.clone();
        whole.add(&grown);
        assert_eq!(whole, now);
        assert!(now.since(&now).is_empty());
        assert!(!grown.is_empty());
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(dir.path()), b"{").unwrap();
        assert!(load(dir.path()).unwrap_err().contains("do not decode"));
    }

    #[test]
    fn the_sharing_switch_is_not_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = load(dir.path()).unwrap();
        settings.sharing = true;
        settings.allowed_endpoints.push("chat".into());
        save(dir.path(), &settings).unwrap();
        let saved = std::fs::read_to_string(settings_path(dir.path())).unwrap();
        assert!(!saved.contains("\"sharing\""), "{saved}");
        let loaded = load(dir.path()).unwrap();
        assert!(!loaded.sharing);
        assert_eq!(loaded.allowed_endpoints, ["chat"]);
        // A file an older Pumas saved with sharing on still loads, with
        // sharing off and everything else kept.
        std::fs::write(
            settings_path(dir.path()),
            br#"{"version":1,"sharing":true,"allowed_endpoints":["chat"]}"#,
        )
        .unwrap();
        let older = load(dir.path()).unwrap();
        assert!(!older.sharing);
        assert_eq!(older.allowed_endpoints, ["chat"]);
    }
}
