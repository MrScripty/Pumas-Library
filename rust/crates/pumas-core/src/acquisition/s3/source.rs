//! Source location, authentication selection and refusal reasons for S3 readers.
//!
//! A caller selects one authentication mode explicitly. Ambient modes (the
//! standard AWS chain or a named shared-config profile) are resolved by the
//! maintained `aws-config` providers over Pumas' own reqwest transport; the
//! resolved secrets stay in memory and never enter artifact identity, records,
//! progress or diagnostics.
use std::{fmt, num::NonZeroUsize, sync::Arc, time::Duration};

use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_smithy_runtime_api::client::{
    http::{
        HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
    },
    orchestrator::HttpRequest,
    result::ConnectorError,
    runtime_components::RuntimeComponents,
};
use aws_smithy_types::body::SdkBody;
use futures::StreamExt;
use http_body_util::StreamBody;

use super::{sdk, S3Addressing, S3Credentials, S3Reader, S3ReaderConfig, S3ReaderError};

/// One explicitly selected credential source for a reader.
pub enum S3Authentication {
    /// Unsigned requests for public buckets.
    Anonymous,
    /// Request-scoped access key, secret and optional session token.
    Explicit(S3Credentials),
    /// The standard AWS chain: environment, shared config/credentials files
    /// (including SSO and `credential_process`), web identity, ECS and IMDS.
    DefaultChain,
    /// One named profile from the shared AWS config/credentials files.
    Profile(String),
}

impl fmt::Debug for S3Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Anonymous => "S3Authentication::Anonymous",
            Self::Explicit(_) => "S3Authentication::Explicit([REDACTED])",
            Self::DefaultChain => "S3Authentication::DefaultChain",
            Self::Profile(_) => "S3Authentication::Profile",
        })
    }
}

/// Concurrent ranged GETs per object and the bytes requested by each. Every
/// in-flight range is buffered in memory before it is written in order, so the
/// memory bound of one transfer is `connections × chunk_bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S3TransferParallelism {
    pub connections: NonZeroUsize,
    pub chunk_bytes: NonZeroUsize,
}

impl Default for S3TransferParallelism {
    fn default() -> Self {
        Self {
            connections: NonZeroUsize::new(4).expect("nonzero"),
            chunk_bytes: NonZeroUsize::new(16 * 1024 * 1024).expect("nonzero"),
        }
    }
}

/// Reader options beyond the source location in [`S3ReaderConfig`].
#[derive(Debug)]
pub struct S3ReaderOptions {
    pub authentication: S3Authentication,
    pub parallelism: S3TransferParallelism,
}

impl Default for S3ReaderOptions {
    fn default() -> Self {
        Self {
            authentication: S3Authentication::Anonymous,
            parallelism: S3TransferParallelism::default(),
        }
    }
}

/// Why an object store refused a request. Codes are the store's documented
/// error identifiers; provider message text is never retained.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum S3RefusalReason {
    /// 403 AccessDenied (or an unsigned request to a private bucket).
    AccessDenied,
    /// The access key, session token or its expiry was rejected.
    InvalidCredentials,
    /// The request signature did not match; usually a wrong secret key.
    SignatureMismatch,
    /// The local clock differs too much from the store's clock.
    ClockSkew,
    /// The bucket lives in another region. `region` is the store's
    /// `x-amz-bucket-region` answer when it supplied a well-formed one.
    WrongRegion { region: Option<String> },
    /// NoSuchBucket.
    BucketNotFound,
    /// SlowDown / 503 / 429; retryable.
    Throttled,
    /// No credentials could be obtained from the selected ambient source.
    CredentialsUnavailable,
}

impl fmt::Display for S3RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => f.write_str(
                "access denied; check the bucket policy and that the selected credentials may read it",
            ),
            Self::InvalidCredentials => {
                f.write_str("the access key or session token was rejected or has expired")
            }
            Self::SignatureMismatch => {
                f.write_str("the request signature was rejected; check the secret access key")
            }
            Self::ClockSkew => {
                f.write_str("the local clock differs too much from the object store's clock")
            }
            Self::WrongRegion {
                region: Some(region),
            } => write!(f, "the bucket is in region `{region}`; use that region"),
            Self::WrongRegion { region: None } => {
                f.write_str("the bucket is in a different region than the one selected")
            }
            Self::BucketNotFound => f.write_str("the bucket does not exist"),
            Self::Throttled => f.write_str("the object store is throttling requests"),
            Self::CredentialsUnavailable => f.write_str(
                "no credentials were found in the selected AWS environment, profile, SSO or instance source",
            ),
        }
    }
}

/// `s3://bucket/prefix` split into its bucket and raw key prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Uri {
    pub bucket: String,
    pub prefix: String,
}

impl S3Uri {
    /// Parse an `s3://bucket[/prefix]` URI. The prefix is kept byte-exact
    /// (no percent-decoding); bucket validity is checked by reader construction.
    pub fn parse(value: &str) -> Result<Self, S3ReaderError> {
        let rest = value
            .strip_prefix("s3://")
            .ok_or(S3ReaderError::Configuration("S3 URI must start with s3://"))?;
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.is_empty()
            || prefix.len() > 1024
            || prefix.chars().any(char::is_control)
            || prefix.starts_with('/')
        {
            return Err(S3ReaderError::Configuration("unsupported S3 URI"));
        }
        Ok(Self {
            bucket: bucket.to_owned(),
            prefix: prefix.to_owned(),
        })
    }
}

impl S3ReaderConfig {
    /// AWS S3 regional origin for a bucket. Virtual-hosted addressing is used
    /// when the bucket name is DNS- and TLS-compatible (no dots); otherwise path.
    pub fn aws(region: &str, bucket: &str, operation_timeout: Duration) -> Self {
        let virtual_hosted = !bucket.contains('.');
        let endpoint = if virtual_hosted {
            format!("https://{bucket}.s3.{region}.amazonaws.com")
        } else {
            format!("https://s3.{region}.amazonaws.com")
        };
        Self {
            endpoint,
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            addressing: if virtual_hosted {
                S3Addressing::VirtualHosted
            } else {
                S3Addressing::Path
            },
            allow_http: false,
            operation_timeout,
        }
    }
}

pub(super) fn valid_region_name(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 64
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Plain HTTP signing is admitted only to a literal loopback origin (local
/// MinIO and similar development stores) and only when the caller also set
/// `allow_http`. Remote plaintext stays refused for signed requests.
pub(super) fn loopback_origin(endpoint: &url::Url) -> bool {
    match endpoint.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

impl S3Reader {
    /// Construct a reader with an explicitly selected authentication mode and
    /// transfer parallelism. Ambient modes are resolved once here so a missing
    /// credential source fails before any object request with
    /// [`S3RefusalReason::CredentialsUnavailable`]; the provider then refreshes
    /// expiring credentials for the reader's lifetime. Redirects and proxies
    /// stay disabled; signed plaintext requires a literal loopback origin.
    pub async fn connect(
        config: S3ReaderConfig,
        options: S3ReaderOptions,
    ) -> Result<Self, S3ReaderError> {
        let parallelism = options.parallelism;
        let mut reader = match options.authentication {
            S3Authentication::Anonymous => Self::new(config)?,
            S3Authentication::Explicit(credentials) => {
                let endpoint = url::Url::parse(&config.endpoint).map_err(|_| {
                    S3ReaderError::Configuration("endpoint must be an absolute origin")
                })?;
                if endpoint.scheme() == "http" && config.allow_http && loopback_origin(&endpoint) {
                    Self::build(config, super::Authentication::LoopbackExplicit(credentials))?
                } else {
                    Self::new_authenticated(config, credentials)?
                }
            }
            S3Authentication::DefaultChain => {
                let provider = ambient_provider(&config, None).await?;
                Self::build_ambient(config, provider)?
            }
            S3Authentication::Profile(name) => {
                if name.is_empty()
                    || name.len() > 128
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b))
                {
                    return Err(S3ReaderError::Configuration("invalid AWS profile name"));
                }
                let provider = ambient_provider(&config, Some(name)).await?;
                Self::build_ambient(config, provider)?
            }
        };
        reader.parallelism = parallelism;
        Ok(reader)
    }

    fn build_ambient(
        config: S3ReaderConfig,
        provider: SharedCredentialsProvider,
    ) -> Result<Self, S3ReaderError> {
        let endpoint = url::Url::parse(&config.endpoint)
            .map_err(|_| S3ReaderError::Configuration("endpoint must be an absolute origin"))?;
        if endpoint.scheme() == "http" && config.allow_http && loopback_origin(&endpoint) {
            Self::build(config, super::Authentication::LoopbackAmbient(provider))
        } else {
            Self::build(config, super::Authentication::Ambient(provider))
        }
    }
}

async fn ambient_provider(
    config: &S3ReaderConfig,
    profile: Option<String>,
) -> Result<SharedCredentialsProvider, S3ReaderError> {
    use aws_config::{
        default_provider::credentials::DefaultCredentialsChain,
        profile::ProfileFileCredentialsProvider, provider_config::ProviderConfig,
    };
    let transport = CredentialTransport::new(config.operation_timeout)?;
    let region = aws_sdk_s3::config::Region::new(config.region.clone());
    let provider_config = ProviderConfig::without_region()
        .with_region(Some(region.clone()))
        .with_http_client(transport);
    // Credential providers trace their own selection; keep that out of the
    // process subscriber the same way the SDK client is scoped.
    let provider = sdk::scoped(async {
        match profile {
            Some(name) => SharedCredentialsProvider::new(
                ProfileFileCredentialsProvider::builder()
                    .configure(&provider_config)
                    .profile_name(name)
                    .build(),
            ),
            None => SharedCredentialsProvider::new(
                DefaultCredentialsChain::builder()
                    .configure(provider_config)
                    .region(region)
                    .build()
                    .await,
            ),
        }
    })
    .await;
    let resolved = tokio::time::timeout(
        config.operation_timeout,
        sdk::scoped(provider.provide_credentials()),
    )
    .await
    .map_err(|_| S3ReaderError::TimedOut)?;
    match resolved {
        Ok(_) => Ok(provider),
        Err(_) => Err(S3ReaderError::Refused(
            S3RefusalReason::CredentialsUnavailable,
        )),
    }
}

/// HTTP for credential providers only (IMDS, ECS, SSO portal, STS). It has no
/// proxy or redirect authority and bounds every response body.
#[derive(Clone, Debug)]
struct CredentialTransport {
    client: Arc<reqwest::Client>,
}

impl CredentialTransport {
    fn new(timeout: Duration) -> Result<Self, S3ReaderError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(timeout)
            .build()?;
        Ok(Self {
            client: Arc::new(client),
        })
    }
}

fn credential_transport_error(message: &'static str) -> ConnectorError {
    ConnectorError::io(Box::new(std::io::Error::other(message)))
}

impl HttpClient for CredentialTransport {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}

impl HttpConnector for CredentialTransport {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let client = Arc::clone(&self.client);
        HttpConnectorFuture::new(async move {
            const LIMIT: usize = 1024 * 1024;
            let request = request
                .try_into_http1x()
                .map_err(|_| credential_transport_error("invalid credential request"))?;
            let (parts, body) = request.into_parts();
            let body = body.bytes().map(<[u8]>::to_vec).unwrap_or_default();
            let url = url::Url::parse(&parts.uri.to_string())
                .map_err(|_| credential_transport_error("invalid credential target"))?;
            let response = client
                .request(parts.method, url)
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|_| credential_transport_error("credential request failed"))?;
            let status = response.status();
            let headers = response.headers().clone();
            let stream = response.bytes_stream().scan(LIMIT, |remaining, item| {
                let frame: Result<_, aws_smithy_runtime_api::box_error::BoxError> = match item {
                    Ok(bytes) if bytes.len() <= *remaining => {
                        *remaining -= bytes.len();
                        Ok(http_body::Frame::data(bytes))
                    }
                    Ok(_) => Err(std::io::Error::other("credential response too large").into()),
                    Err(_) => Err(std::io::Error::other("credential response failed").into()),
                };
                futures::future::ready(Some(frame))
            });
            let mut response = http::Response::builder()
                .status(status)
                .body(SdkBody::from_body_1_x(StreamBody::new(stream)))
                .map_err(|_| credential_transport_error("invalid credential response"))?;
            *response.headers_mut() = headers;
            response
                .try_into()
                .map_err(|_| credential_transport_error("invalid credential response"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_preserves_bucket_and_exact_prefix() {
        assert_eq!(
            S3Uri::parse("s3://models/team a/llm/").unwrap(),
            S3Uri {
                bucket: "models".into(),
                prefix: "team a/llm/".into()
            }
        );
        assert_eq!(S3Uri::parse("s3://models").unwrap().prefix, "");
        for bad in [
            "https://x/y",
            "s3://",
            "s3:///k",
            "s3://b//k",
            "s3://b/\u{7}",
        ] {
            assert!(S3Uri::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn aws_origin_uses_virtual_hosting_only_for_dotless_buckets() {
        let plain = S3ReaderConfig::aws("eu-west-1", "models", Duration::from_secs(1));
        assert_eq!(plain.endpoint, "https://models.s3.eu-west-1.amazonaws.com");
        assert!(matches!(plain.addressing, S3Addressing::VirtualHosted));
        let dotted = S3ReaderConfig::aws("us-east-1", "a.b", Duration::from_secs(1));
        assert_eq!(dotted.endpoint, "https://s3.us-east-1.amazonaws.com");
        assert!(matches!(dotted.addressing, S3Addressing::Path));
    }

    #[test]
    fn loopback_signing_admits_only_literal_local_origins() {
        for (origin, expected) in [
            ("http://127.0.0.1:9000", true),
            ("http://[::1]:9000", true),
            ("http://localhost:9000", true),
            ("http://192.168.1.4:9000", false),
            ("http://minio.example:9000", false),
        ] {
            assert_eq!(
                loopback_origin(&url::Url::parse(origin).unwrap()),
                expected,
                "{origin}"
            );
        }
    }

    #[tokio::test]
    async fn invalid_profile_names_refuse_before_any_lookup() {
        let config = S3ReaderConfig::aws("us-east-1", "models", Duration::from_secs(1));
        let error = S3Reader::connect(
            config,
            S3ReaderOptions {
                authentication: S3Authentication::Profile("bad name".into()),
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(error, S3ReaderError::Configuration(_)));
    }

    #[test]
    fn refusal_reasons_name_the_corrective_action() {
        assert!(S3RefusalReason::WrongRegion {
            region: Some("eu-west-1".into())
        }
        .to_string()
        .contains("eu-west-1"));
        assert!(S3RefusalReason::ClockSkew.to_string().contains("clock"));
        assert!(format!(
            "{:?}",
            S3Authentication::Explicit(
                S3Credentials::new("AKIA".into(), "secret".into(), None).unwrap()
            )
        )
        .contains("REDACTED"));
    }
}
