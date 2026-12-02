//! `start_s3_prefix_import`: import the model under an `s3://bucket/prefix`.
//! The backend detects the layout and primary file; the caller supplies only
//! the location, an explicit credential mode and catalog metadata.
use super::{validate_s3_id, validate_s3_text, PublicError, S3AddressingWire, S3CredentialParams};
use serde::Deserialize;

/// Explicitly selected credential source. Only `explicit` carries secrets, and
/// those are one-request access material that is never stored.
#[derive(Default, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum S3PrefixCredentialsWire {
    /// Unsigned requests (public buckets).
    #[default]
    Anonymous,
    /// The standard AWS chain: environment, shared config/credentials (SSO,
    /// `credential_process`), web identity, ECS and EC2 instance metadata.
    DefaultChain,
    /// One named profile from the shared AWS config/credentials files.
    Profile {
        #[cfg_attr(
            feature = "export-contract",
            schemars(length(min = 1, max = 128), regex(pattern = "^[A-Za-z0-9._@+-]+$"))
        )]
        profile: String,
    },
    /// Request-scoped access key, secret and optional session token.
    Explicit(S3CredentialParams),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct S3PrefixImportParams {
    #[cfg_attr(
        feature = "export-contract",
        schemars(regex(
            pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
        ))
    )]
    pub operation_id: String,
    /// `s3://bucket/prefix`. A prefix without a trailing `/` names a
    /// directory, or one exact object when a key equals it.
    #[cfg_attr(
        feature = "export-contract",
        schemars(length(min = 6, max = 1100), regex(pattern = "^s3://[^/]+(/.*)?$"))
    )]
    pub uri: String,
    /// Object-store origin. Omitted means AWS S3 in `region` (default
    /// `us-east-1`), following the bucket's actual region once if it differs.
    #[serde(default)]
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 4096)))]
    pub endpoint: Option<String>,
    #[serde(default)]
    #[cfg_attr(
        feature = "export-contract",
        schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9-]+$"))
    )]
    pub region: Option<String>,
    /// Required with `endpoint`; ignored for AWS (derived from the bucket name).
    #[serde(default)]
    pub addressing: Option<S3AddressingWire>,
    /// Admit `http://` for a literal loopback `endpoint` (local MinIO).
    #[serde(default)]
    pub allow_loopback_http: bool,
    /// Logical path (relative to the prefix) of the primary weight file when
    /// the prefix holds several candidates.
    #[serde(default)]
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 1024)))]
    pub primary: Option<String>,
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 255)))]
    pub family: String,
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 255)))]
    pub official_name: String,
    /// Optional model-type hint (`llm`, `embedding`, ...), taken the way
    /// `start_model_download_from_hf` takes `model_type`: file facts outrank
    /// it and the record keeps it as the requested type.
    #[serde(default)]
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 255)))]
    pub model_type: Option<String>,
    /// Optional task hint, a Hugging Face `pipeline_tag` such as
    /// `feature-extraction`. A task the package's own model card declares
    /// outranks it.
    #[serde(default)]
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1, max = 255)))]
    pub pipeline_tag: Option<String>,
    #[serde(default)]
    pub credentials: S3PrefixCredentialsWire,
}

/// Validate the optional model-type and task hints of an S3 import.
pub(crate) fn validate_import_hints(
    model_type: Option<&str>,
    pipeline_tag: Option<&str>,
) -> Result<(), PublicError> {
    if let Some(model_type) = model_type {
        validate_s3_text("model_type", model_type, 255)?;
    }
    if let Some(pipeline_tag) = pipeline_tag {
        validate_s3_text("pipeline_tag", pipeline_tag, 255)?;
    }
    Ok(())
}

impl S3PrefixImportParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        validate_s3_id(&self.operation_id)?;
        validate_s3_text("family", &self.family, 255)?;
        validate_s3_text("official_name", &self.official_name, 255)?;
        validate_import_hints(self.model_type.as_deref(), self.pipeline_tag.as_deref())?;
        validate_s3_text("uri", &self.uri, 1100)?;
        if !self.uri.starts_with("s3://") {
            return Err(PublicError::invalid_params_because(
                "`uri` must be an s3://bucket/prefix URI",
            ));
        }
        if let Some(region) = &self.region {
            if region.is_empty()
                || region.len() > 64
                || !region
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(PublicError::invalid_params_because(
                    "`region` must be 1 to 64 lowercase letters, digits or hyphens",
                ));
            }
        }
        match (&self.endpoint, self.addressing) {
            (Some(endpoint), Some(_)) => {
                validate_prefix_endpoint(endpoint, self.allow_loopback_http)?
            }
            (Some(_), None) => {
                return Err(PublicError::invalid_params_because(
                    "`addressing` is required with a custom `endpoint`",
                ))
            }
            (None, _) if self.allow_loopback_http => {
                return Err(PublicError::invalid_params_because(
                    "`allow_loopback_http` requires a loopback `endpoint`",
                ))
            }
            (None, _) => {}
        }
        if let Some(primary) = &self.primary {
            validate_s3_text("primary", primary, 1024)?;
            if primary
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            {
                return Err(PublicError::invalid_params_because(
                    "`primary` must be a relative path without empty, `.` or `..` segments",
                ));
            }
        }
        match &self.credentials {
            S3PrefixCredentialsWire::Profile { profile }
                if profile.is_empty()
                    || profile.len() > 128
                    || !profile
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b)) =>
            {
                Err(PublicError::invalid_params_because(
                    "`credentials.profile` must be 1 to 128 letters, digits or `._@+-`",
                ))
            }
            S3PrefixCredentialsWire::Explicit(credentials) => credentials.validate(),
            _ => Ok(()),
        }
    }
}

/// An `https://` origin, or `http://` to a literal loopback host when allowed.
fn validate_prefix_endpoint(endpoint: &str, allow_loopback_http: bool) -> Result<(), PublicError> {
    let reason = || {
        PublicError::invalid_params_because(
            "`endpoint` must be an https:// origin (or http:// to localhost with `allow_loopback_http`) without credentials, path, query or fragment",
        )
    };
    let url = url::Url::parse(endpoint).map_err(|_| reason())?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    let scheme_ok = match url.scheme() {
        "https" => true,
        "http" => allow_loopback_http && loopback,
        _ => false,
    };
    if !scheme_ok
        || endpoint.trim() != endpoint
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(reason());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(value: serde_json::Value) -> Result<S3PrefixImportParams, String> {
        let mut base = serde_json::json!({
            "operation_id": "00000000-0000-4000-8000-000000000001",
            "uri": "s3://models/llama/",
            "family": "llama",
            "official_name": "Llama",
        });
        base.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        let parsed: S3PrefixImportParams =
            serde_json::from_value(base).map_err(|e| e.to_string())?;
        parsed.validate().map_err(|e| e.message.to_string())?;
        Ok(parsed)
    }

    #[test]
    fn aws_default_and_custom_endpoints_are_admitted_with_explicit_modes() {
        assert!(params(serde_json::json!({})).is_ok());
        assert!(params(
            serde_json::json!({"region":"eu-west-1","credentials":{"mode":"default_chain"}})
        )
        .is_ok());
        assert!(
            params(serde_json::json!({"credentials":{"mode":"profile","profile":"work"}})).is_ok()
        );
        assert!(params(serde_json::json!({
            "endpoint":"https://abc.r2.cloudflarestorage.com","region":"auto","addressing":"path",
            "credentials":{"mode":"explicit","access_key_id":"AKIA1","secret_access_key":"s3cr3t","session_token":null}
        })).is_ok());
        assert!(params(serde_json::json!({
            "endpoint":"http://127.0.0.1:9000","addressing":"path","allow_loopback_http":true
        }))
        .is_ok());
    }

    #[test]
    fn unsafe_or_incomplete_sources_are_refused_with_reasons() {
        for bad in [
            serde_json::json!({"uri":"https://models/llama"}),
            serde_json::json!({"endpoint":"https://s3.example"}),
            serde_json::json!({"endpoint":"http://s3.example","addressing":"path","allow_loopback_http":true}),
            serde_json::json!({"endpoint":"http://127.0.0.1:9000","addressing":"path"}),
            serde_json::json!({"allow_loopback_http":true}),
            serde_json::json!({"region":"EU WEST"}),
            serde_json::json!({"primary":"../x.gguf"}),
            serde_json::json!({"credentials":{"mode":"profile","profile":"a b"}}),
            serde_json::json!({"credentials":{"mode":"secret_store"}}),
            serde_json::json!({"unknown":true}),
        ] {
            assert!(params(bad.clone()).is_err(), "{bad}");
        }
    }
}
