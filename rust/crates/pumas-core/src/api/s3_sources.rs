//! Saved S3 sources. Non-secret configuration (location, region, addressing,
//! credential mode, profile name) lives in `launcher-data/metadata/s3-sources.json`;
//! a source's access key, secret and session token live only in the shared
//! secret store, the OS keychain (`crate::secret_store`, ADR 0016). Secrets
//! never appear in the file, logs, results or errors.
use crate::{
    acquisition::{S3Credentials, S3Uri},
    PumasApi, PumasError, Result,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SOURCES_FILE: &str = "s3-sources.json";
const MAX_SOURCES: usize = 256;

/// Endpoint addressing for a saved source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3SourceAddressing {
    Path,
    VirtualHosted,
}

/// How a saved source authenticates. Only `keychain` holds secrets, and those
/// are stored in the OS keychain, never in Pumas configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum S3SourceCredentialMode {
    Anonymous,
    DefaultChain,
    Profile { profile: String },
    Keychain,
}

/// Non-secret configuration of one saved source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3SourceConfig {
    pub name: String,
    /// `s3://bucket/prefix`.
    pub uri: String,
    /// Custom origin; omitted means AWS S3 in `region`.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub addressing: Option<S3SourceAddressing>,
    #[serde(default)]
    pub allow_loopback_http: bool,
    pub credentials: S3SourceCredentialMode,
}

/// A saved source as reported to callers. `has_stored_secret` says whether
/// the keychain holds this source's secret; the secret itself is never returned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3SavedSource {
    pub id: String,
    #[serde(flatten)]
    pub config: S3SourceConfig,
    pub has_stored_secret: bool,
}

/// Access material for a `keychain` source. Not serializable; Debug is redacted.
pub struct S3SourceSecret {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl std::fmt::Debug for S3SourceSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3SourceSecret([REDACTED])")
    }
}

/// What to do with a source's stored secret on update.
#[derive(Debug)]
pub enum S3SecretUpdate {
    Keep,
    Replace(S3SourceSecret),
}

/// Whether secrets can be stored on this host, with the reason when not: the
/// shared secret store's status for S3 sources.
pub type S3KeychainStatus = crate::secret_store::SecretStoreStatus;

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SourcesDocument {
    version: u32,
    sources: Vec<StoredSource>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredSource {
    id: String,
    #[serde(flatten)]
    config: S3SourceConfig,
}

fn invalid(message: impl Into<String>) -> PumasError {
    PumasError::Validation {
        field: "s3.source".into(),
        message: message.into(),
    }
}

impl S3SourceConfig {
    /// Complete validation; the same rules as a one-off prefix import.
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name.len() > 255
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid("source name must be 1 to 255 visible characters"));
        }
        S3Uri::parse(&self.uri).map_err(|error| invalid(error.to_string()))?;
        if let Some(region) = &self.region {
            if region.is_empty()
                || region.len() > 64
                || !region
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(invalid(
                    "region must be lowercase letters, digits or hyphens",
                ));
            }
        }
        match (&self.endpoint, self.addressing) {
            (Some(endpoint), Some(_)) => validate_endpoint(endpoint, self.allow_loopback_http)?,
            (Some(_), None) => {
                return Err(invalid("addressing is required with a custom endpoint"))
            }
            (None, _) if self.allow_loopback_http => {
                return Err(invalid("loopback HTTP requires a loopback endpoint"))
            }
            (None, _) => {}
        }
        if let S3SourceCredentialMode::Profile { profile } = &self.credentials {
            if profile.is_empty()
                || profile.len() > 128
                || !profile
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b))
            {
                return Err(invalid("profile must be 1 to 128 letters, digits or ._@+-"));
            }
        }
        Ok(())
    }
}

fn validate_endpoint(endpoint: &str, allow_loopback_http: bool) -> Result<()> {
    let url = url::Url::parse(endpoint).map_err(|_| invalid("endpoint must be an origin URL"))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    let scheme_ok =
        url.scheme() == "https" || (url.scheme() == "http" && allow_loopback_http && loopback);
    if !scheme_ok
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(invalid(
            "endpoint must be an https:// origin (http:// only to localhost) without credentials, path or query",
        ));
    }
    Ok(())
}

fn validate_secret(secret: &S3SourceSecret) -> Result<()> {
    // The reader's own constructor is the canonical validator.
    S3Credentials::new(
        secret.access_key_id.clone(),
        secret.secret_access_key.clone(),
        secret.session_token.clone(),
    )
    .map(|_| ())
    .map_err(|_| invalid("credentials must be visible ASCII; the access key may not contain / , ="))
}

/// The shared secret store holds each `keychain` source's secret under the
/// `pumas-library.s3-source` service, the source ID as the account, as JSON.
/// Store access blocks; callers run it on a blocking thread. Errors carry the
/// store's fixed reasons, never store messages.
mod keychain {
    use super::*;
    use crate::secret_store::{Secret, SecretKind, SecretStore};

    const KIND: SecretKind = SecretKind::S3Source;

    pub(super) fn status(store: &SecretStore) -> S3KeychainStatus {
        store.status(KIND)
    }

    pub(super) fn store(
        store: &SecretStore,
        id: &str,
        secret: &S3SourceSecret,
    ) -> std::result::Result<(), String> {
        let value = Secret::new(
            serde_json::json!({
                "access_key_id": secret.access_key_id,
                "secret_access_key": secret.secret_access_key,
                "session_token": secret.session_token,
            })
            .to_string(),
        );
        store
            .store(KIND, id, &value)
            .map_err(|refusal| refusal.into_reason())
    }

    pub(super) fn load(
        store: &SecretStore,
        id: &str,
    ) -> std::result::Result<Option<S3SourceSecret>, String> {
        let Some(value) = store
            .load(KIND, id)
            .map_err(|refusal| refusal.into_reason())?
        else {
            return Ok(None);
        };
        let value: serde_json::Value = serde_json::from_str(value.expose())
            .map_err(|_| "the stored secret is unreadable".to_string())?;
        let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        Ok(Some(S3SourceSecret {
            access_key_id: text("access_key_id").ok_or("the stored secret is incomplete")?,
            secret_access_key: text("secret_access_key")
                .ok_or("the stored secret is incomplete")?,
            session_token: text("session_token"),
        }))
    }

    pub(super) fn delete(store: &SecretStore, id: &str) -> std::result::Result<(), String> {
        store
            .delete(KIND, id)
            .map_err(|refusal| refusal.into_reason())
    }
}

/// Serializes every read-change-write of the saved-source file in this
/// process (one Pumas owner per library), so overlapping RPC commands cannot
/// lose or resurrect sources.
static SOURCES_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Remove a secret its source no longer uses. The configuration change is
/// already committed, so a keychain failure leaves an unreferenced entry; it
/// is reported without its content.
async fn forget_secret(secrets: crate::secret_store::SecretStore, id: &str) {
    let key = id.to_owned();
    match blocking(move || keychain::delete(&secrets, &key)).await {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => tracing::warn!("Could not remove an unused S3 source secret: {reason}"),
        Err(_) => tracing::warn!("Could not remove an unused S3 source secret"),
    }
}

fn keychain_refused(reason: String) -> PumasError {
    PumasError::Validation {
        field: "s3.keychain".into(),
        message: reason,
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    crate::secret_store::off_runtime(work)
        .await
        .map_err(|_| PumasError::Other("S3 source keychain task failed".into()))
}

impl PumasApi {
    fn s3_sources_path(&self) -> PathBuf {
        self.launcher_data_dir().join("metadata").join(SOURCES_FILE)
    }

    async fn read_s3_sources(&self) -> Result<SourcesDocument> {
        let path = self.s3_sources_path();
        let document =
            blocking(move || crate::metadata::atomic_read_json::<SourcesDocument>(&path))
                .await??
                .unwrap_or(SourcesDocument {
                    version: 1,
                    sources: Vec::new(),
                });
        if document.version != 1 {
            return Err(invalid("unsupported saved-source file version"));
        }
        Ok(document)
    }

    async fn write_s3_sources(&self, document: SourcesDocument) -> Result<()> {
        let path = self.s3_sources_path();
        blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            crate::metadata::atomic_write_json(&path, &document, false)
        })
        .await?
    }

    /// Whether this host can store S3 secrets in its OS keychain.
    pub async fn s3_keychain_status(&self) -> Result<S3KeychainStatus> {
        let secrets = self.secret_store();
        blocking(move || keychain::status(&secrets)).await
    }

    /// All saved sources, without secrets.
    pub async fn list_s3_sources(&self) -> Result<Vec<S3SavedSource>> {
        let document = self.read_s3_sources().await?;
        let mut listed = Vec::with_capacity(document.sources.len());
        for source in document.sources {
            let has_stored_secret = if source.config.credentials == S3SourceCredentialMode::Keychain
            {
                let id = source.id.clone();
                let secrets = self.secret_store();
                matches!(
                    blocking(move || keychain::load(&secrets, &id)).await?,
                    Ok(Some(_))
                )
            } else {
                false
            };
            listed.push(S3SavedSource {
                id: source.id,
                config: source.config,
                has_stored_secret,
            });
        }
        Ok(listed)
    }

    /// Save a new source. A `keychain` source requires its secret, which is
    /// stored in the OS keychain before the configuration is written; without
    /// a keychain the save is refused with the reason.
    pub async fn create_s3_source(
        &self,
        config: S3SourceConfig,
        secret: Option<S3SourceSecret>,
    ) -> Result<S3SavedSource> {
        config.validate()?;
        let keychain = config.credentials == S3SourceCredentialMode::Keychain;
        match (&secret, keychain) {
            (None, true) => return Err(invalid("a keychain source needs its credentials")),
            (Some(_), false) => return Err(invalid("only a keychain source stores credentials")),
            (Some(secret), true) => validate_secret(secret)?,
            (None, false) => {}
        }
        let _serialized = SOURCES_LOCK.lock().await;
        let mut document = self.read_s3_sources().await?;
        if document.sources.len() >= MAX_SOURCES {
            return Err(invalid("too many saved sources; delete one first"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        if let Some(secret) = secret {
            let key = id.clone();
            let secrets = self.secret_store();
            blocking(move || keychain::store(&secrets, &key, &secret))
                .await?
                .map_err(keychain_refused)?;
        }
        document.sources.push(StoredSource {
            id: id.clone(),
            config: config.clone(),
        });
        if let Err(error) = self.write_s3_sources(document).await {
            let key = id.clone();
            let secrets = self.secret_store();
            let _ = blocking(move || keychain::delete(&secrets, &key)).await;
            return Err(error);
        }
        Ok(S3SavedSource {
            id,
            config,
            has_stored_secret: keychain,
        })
    }

    /// Replace a source's configuration and, optionally, its stored secret.
    /// Leaving `keychain` mode deletes the stored secret.
    pub async fn update_s3_source(
        &self,
        id: &str,
        config: S3SourceConfig,
        secret: S3SecretUpdate,
    ) -> Result<S3SavedSource> {
        config.validate()?;
        let _serialized = SOURCES_LOCK.lock().await;
        let mut document = self.read_s3_sources().await?;
        let index = document
            .sources
            .iter()
            .position(|source| source.id == id)
            .ok_or_else(|| invalid("no saved source has this ID"))?;
        let was_keychain =
            document.sources[index].config.credentials == S3SourceCredentialMode::Keychain;
        let keychain = config.credentials == S3SourceCredentialMode::Keychain;
        let key = id.to_owned();
        let mut stored_new_secret = false;
        match secret {
            S3SecretUpdate::Replace(secret) => {
                if !keychain {
                    return Err(invalid("only a keychain source stores credentials"));
                }
                validate_secret(&secret)?;
                let secrets = self.secret_store();
                blocking(move || keychain::store(&secrets, &key, &secret))
                    .await?
                    .map_err(keychain_refused)?;
                stored_new_secret = !was_keychain;
            }
            S3SecretUpdate::Keep if keychain => {
                let secrets = self.secret_store();
                if !matches!(
                    blocking(move || keychain::load(&secrets, &key)).await?,
                    Ok(Some(_))
                ) {
                    return Err(invalid("a keychain source needs its credentials"));
                }
            }
            S3SecretUpdate::Keep => {}
        }
        document.sources[index].config = config.clone();
        if let Err(error) = self.write_s3_sources(document).await {
            // The old configuration is still current; drop a secret it never had.
            if stored_new_secret {
                let key = id.to_owned();
                let secrets = self.secret_store();
                let _ = blocking(move || keychain::delete(&secrets, &key)).await;
            }
            return Err(error);
        }
        // Only after the new configuration is committed does a secret it no
        // longer uses go away; a failure leaves the configuration correct.
        if was_keychain && !keychain {
            forget_secret(self.secret_store(), id).await;
        }
        Ok(S3SavedSource {
            id: id.to_owned(),
            config,
            has_stored_secret: keychain,
        })
    }

    /// Delete a source and, after the configuration change is committed, its
    /// stored secret. Returns whether it existed.
    pub async fn delete_s3_source(&self, id: &str) -> Result<bool> {
        let _serialized = SOURCES_LOCK.lock().await;
        let mut document = self.read_s3_sources().await?;
        let Some(index) = document.sources.iter().position(|source| source.id == id) else {
            return Ok(false);
        };
        let removed = document.sources.remove(index);
        self.write_s3_sources(document).await?;
        if removed.config.credentials == S3SourceCredentialMode::Keychain {
            forget_secret(self.secret_store(), id).await;
        }
        Ok(true)
    }

    /// A source's configuration and, for `keychain` sources, its credentials,
    /// for one import. The credentials stay in memory for that import only.
    pub async fn s3_source_for_import(
        &self,
        id: &str,
    ) -> Result<(S3SourceConfig, Option<S3SourceSecret>)> {
        let document = self.read_s3_sources().await?;
        let source = document
            .sources
            .into_iter()
            .find(|source| source.id == id)
            .ok_or_else(|| invalid("no saved source has this ID"))?;
        if source.config.credentials != S3SourceCredentialMode::Keychain {
            return Ok((source.config, None));
        }
        let key = id.to_owned();
        let secrets = self.secret_store();
        let secret = blocking(move || keychain::load(&secrets, &key))
            .await?
            .map_err(keychain_refused)?
            .ok_or_else(|| invalid("the keychain holds no credentials for this source"))?;
        Ok((source.config, Some(secret)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(credentials: S3SourceCredentialMode) -> S3SourceConfig {
        S3SourceConfig {
            name: "Team models".into(),
            uri: "s3://models/team/".into(),
            endpoint: None,
            region: Some("eu-west-1".into()),
            addressing: None,
            allow_loopback_http: false,
            credentials,
        }
    }

    #[test]
    fn configuration_validates_like_a_prefix_import() {
        assert!(config(S3SourceCredentialMode::DefaultChain)
            .validate()
            .is_ok());
        let mut bad = config(S3SourceCredentialMode::Profile {
            profile: "a b".into(),
        });
        assert!(bad.validate().is_err());
        bad = config(S3SourceCredentialMode::Anonymous);
        bad.endpoint = Some("http://minio.example:9000".into());
        bad.addressing = Some(S3SourceAddressing::Path);
        bad.allow_loopback_http = true;
        assert!(bad.validate().is_err());
        bad.endpoint = Some("http://127.0.0.1:9000".into());
        assert!(bad.validate().is_ok());
        bad.uri = "https://models".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn stored_configuration_holds_no_secret_fields() {
        let stored = StoredSource {
            id: "id".into(),
            config: config(S3SourceCredentialMode::Keychain),
        };
        let text = serde_json::to_string(&stored).unwrap();
        assert_eq!(
            text,
            r#"{"id":"id","name":"Team models","uri":"s3://models/team/","endpoint":null,"region":"eu-west-1","addressing":null,"allow_loopback_http":false,"credentials":{"mode":"keychain"}}"#
        );
        let secret = S3SourceSecret {
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "very-secret".into(),
            session_token: None,
        };
        assert!(!format!("{secret:?}").contains("very-secret"));
    }

    #[test]
    fn secrets_saved_before_the_shared_store_still_load() {
        use crate::secret_store::{SecretKind, SecretStore};
        let (store, memory) = SecretStore::in_memory();
        // Exactly what the pre-ADR-0016 S3 module wrote: this service, the
        // source ID as the account, the triple as JSON.
        memory.put(
            SecretKind::S3Source,
            "source-1",
            r#"{"access_key_id":"AKIAEXAMPLE","secret_access_key":"very-secret","session_token":null}"#,
        );
        assert_eq!(SecretKind::S3Source.service(), "pumas-library.s3-source");
        let loaded = keychain::load(&store, "source-1").unwrap().unwrap();
        assert_eq!(loaded.access_key_id, "AKIAEXAMPLE");
        assert_eq!(loaded.secret_access_key, "very-secret");
        assert_eq!(loaded.session_token, None);

        // A new save is the same shape, so an older Pumas reads it too.
        keychain::store(
            &store,
            "source-2",
            &S3SourceSecret {
                access_key_id: "AKIAOTHER".into(),
                secret_access_key: "other-secret".into(),
                session_token: Some("session".into()),
            },
        )
        .unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&memory.get(SecretKind::S3Source, "source-2").unwrap()).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({
                "access_key_id": "AKIAOTHER",
                "secret_access_key": "other-secret",
                "session_token": "session",
            })
        );
        keychain::delete(&store, "source-2").unwrap();
        assert!(keychain::load(&store, "source-2").unwrap().is_none());
    }

    #[test]
    fn without_a_keychain_s3_secrets_are_refused_with_the_existing_reason() {
        use crate::secret_store::SecretStore;
        let (store, memory) = SecretStore::in_memory();
        memory.set_available(false);
        let reason = keychain::store(
            &store,
            "source-1",
            &S3SourceSecret {
                access_key_id: "AKIAEXAMPLE".into(),
                secret_access_key: "very-secret".into(),
                session_token: None,
            },
        )
        .unwrap_err();
        assert_eq!(
            reason,
            "no OS keychain is available on this host (on Linux, a Secret Service such as GNOME Keyring or KWallet must be running); use an AWS profile, the default credential chain or credentials for one import instead"
        );
        assert!(matches!(
            keychain::status(&store),
            S3KeychainStatus::Unavailable { .. }
        ));
    }
}
