//! Saved S3 sources: create, list, update, delete and import from one.
//! Configuration is decoded and validated by the core owner; secrets travel
//! only in `credentials` on create/update and are stored in the OS keychain.
use super::{validate_s3_id, validate_s3_text, PublicError, S3CredentialParams};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct S3SourceSaveParams {
    /// `{name, uri, endpoint?, region?, addressing?, allow_loopback_http?,
    /// credentials: {mode: anonymous|default_chain|profile|keychain, profile?}}`.
    pub config: Value,
    /// Required for, and only for, `keychain` sources.
    #[serde(default)]
    pub credentials: Option<S3CredentialParams>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct S3SourceUpdateParams {
    pub id: String,
    pub config: Value,
    /// Omitted keeps the stored secret (and removes it when the mode is no
    /// longer `keychain`).
    #[serde(default)]
    pub credentials: Option<S3CredentialParams>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct S3SourceIdParams {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct S3SourceImportParams {
    pub operation_id: String,
    pub source_id: String,
    #[serde(default)]
    pub primary: Option<String>,
    pub family: String,
    pub official_name: String,
}

impl S3SourceIdParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        validate_s3_id(&self.id)
    }
}

impl S3SourceUpdateParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        validate_s3_id(&self.id)?;
        match &self.credentials {
            Some(credentials) => credentials.validate(),
            None => Ok(()),
        }
    }
}

impl S3SourceSaveParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        match &self.credentials {
            Some(credentials) => credentials.validate(),
            None => Ok(()),
        }
    }
}

impl S3SourceImportParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        validate_s3_id(&self.operation_id)?;
        validate_s3_id(&self.source_id)?;
        validate_s3_text("family", &self.family, 255)?;
        validate_s3_text("official_name", &self.official_name, 255)?;
        if let Some(primary) = &self.primary {
            validate_s3_text("primary", primary, 1024)?;
        }
        Ok(())
    }
}

/// Result of a saved-source command. Sources never carry secrets;
/// `has_stored_secret` reports whether the keychain holds one.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum S3SourcesOutcome {
    Listed { sources: Value, keychain: Value },
    Saved { source: Value },
    Deleted { deleted: bool },
    Rejected { error: PublicError },
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_are_closed_and_ids_checked() {
        let id = "00000000-0000-4000-8000-000000000001";
        let ok: S3SourceImportParams = serde_json::from_value(serde_json::json!({
            "operation_id": id, "source_id": id, "family": "f", "official_name": "n"
        }))
        .unwrap();
        assert!(ok.validate().is_ok());
        assert!(
            serde_json::from_value::<S3SourceIdParams>(serde_json::json!({"id": id, "x": 1}))
                .is_err()
        );
        assert!(S3SourceIdParams { id: "nope".into() }.validate().is_err());
    }
}
