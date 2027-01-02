//! One SDK protocol/credential owner over Pumas' closed reqwest transport.
use std::fmt;

use aws_credential_types::{
    provider::future::ProvideCredentials, provider::ProvideCredentials as CredentialProvider,
    Credentials,
};
use aws_sdk_s3::config::{
    endpoint::{Endpoint, EndpointFuture, Params, ResolveEndpoint},
    retry::RetryConfig,
    BehaviorVersion, IdentityCache, Region, ResponseChecksumValidation,
    StalledStreamProtectionConfig,
};
use aws_smithy_runtime_api::client::{
    http::{
        HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
    },
    orchestrator::{HttpRequest, HttpResponse},
    result::{ConnectorError, SdkError},
    runtime_components::RuntimeComponents,
};
use aws_smithy_types::{
    body::SdkBody, byte_stream::ByteStream, error::metadata::ProvideErrorMetadata,
    timeout::TimeoutConfig,
};
use futures::{stream::BoxStream, StreamExt};
use http_body_util::StreamBody;
use tracing::instrument::WithSubscriber;

use super::{S3Addressing, S3ReaderConfig, S3ReaderError};

/// Private per-request authority for a zero-body conditional GET. This is an
/// SDK extension, never a wire header or permission for general whole-object GET.
#[derive(Clone, Debug)]
pub(super) struct ConditionalEmptyRead;

pub(super) fn check_empty_response(
    status: http::StatusCode,
    headers: &http::HeaderMap,
) -> Result<(), ConnectorError> {
    if status.is_success()
        && (status != http::StatusCode::OK
            || headers
                .get(http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                != Some("0")
            || headers.contains_key(http::header::CONTENT_RANGE))
    {
        return Err(transport_error(
            "empty conditional response must be OK and empty",
        ));
    }
    Ok(())
}

pub(super) fn check_read_response(
    status: http::StatusCode,
    headers: &http::HeaderMap,
    range: bool,
    listing: bool,
    empty: bool,
) -> Result<(), ConnectorError> {
    if empty {
        check_empty_response(status, headers)?;
    }
    if listing && status.is_success() && status != http::StatusCode::OK {
        return Err(transport_error("listing response must be OK"));
    }
    if range && status.is_success() && status != http::StatusCode::PARTIAL_CONTENT {
        return Err(transport_error("range response must be partial"));
    }
    Ok(())
}

#[derive(Clone)]
struct ExplicitProvider(Credentials);
impl fmt::Debug for ExplicitProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExplicitProvider([REDACTED])")
    }
}
impl CredentialProvider for ExplicitProvider {
    fn provide_credentials<'a>(&'a self) -> ProvideCredentials<'a>
    where
        Self: 'a,
    {
        ProvideCredentials::ready(Ok(self.0.clone()))
    }
}

#[derive(Debug)]
struct FixedEndpoint {
    url: String,
    bucket: String,
}
impl ResolveEndpoint for FixedEndpoint {
    fn resolve_endpoint<'a>(&'a self, params: &'a Params) -> EndpointFuture<'a> {
        if params.bucket() != Some(self.bucket.as_str()) {
            return EndpointFuture::ready(Err("bucket exceeds explicit source authority".into()));
        }
        EndpointFuture::ready(Ok(Endpoint::builder().url(self.url.clone()).build()))
    }
}

#[derive(Clone, Debug)]
struct ScopedTransport {
    client: reqwest::Client,
    origin: url::Url,
}
fn transport_error(message: &'static str) -> ConnectorError {
    ConnectorError::io(Box::new(std::io::Error::other(message)))
}
impl HttpClient for ScopedTransport {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        // The immutable caller budget is configured on this one reqwest pool;
        // the reader additionally bounds the complete operation/body/writer.
        SharedHttpConnector::new(self.clone())
    }
}
impl HttpConnector for ScopedTransport {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let transport = self.clone();
        HttpConnectorFuture::new(async move {
            let mut request = request
                .try_into_http1x()
                .map_err(|_| transport_error("invalid SDK HTTP request"))?;
            let url = url::Url::parse(&request.uri().to_string())
                .map_err(|_| transport_error("invalid SDK target"))?;
            if url.origin() != transport.origin.origin()
                || !matches!(*request.method(), http::Method::GET | http::Method::HEAD)
            {
                return Err(transport_error(
                    "SDK request exceeded explicit read authority",
                ));
            }
            for name in ["authorization", "x-amz-security-token"] {
                if let Some(value) = request.headers_mut().get_mut(name) {
                    value.set_sensitive(true);
                }
            }
            if request.body().bytes() != Some(&[][..]) {
                return Err(transport_error("unsupported request body"));
            }
            let (parts, _) = request.into_parts();
            let listing_budget = parts
                .extensions
                .get::<super::list_xml::ListingBodyBudget>()
                .map(|budget| budget.0);
            let range_request = parts.method == http::Method::GET
                && parts.headers.contains_key(http::header::RANGE);
            let empty_read = parts.extensions.get::<ConditionalEmptyRead>().is_some();
            if empty_read
                && (parts.method != http::Method::GET
                    || range_request
                    || listing_budget.is_some()
                    || !parts.headers.contains_key(http::header::IF_MATCH)
                    || url.query_pairs().any(|(key, _)| key == "versionId"))
            {
                return Err(transport_error("invalid empty conditional read authority"));
            }
            if parts.method == http::Method::GET
                && !range_request
                && !empty_read
                && (listing_budget.is_none()
                    || !url
                        .query_pairs()
                        .any(|(name, value)| name == "list-type" && value == "2"))
            {
                return Err(transport_error(
                    "GET requires explicit range or guarded listing authority",
                ));
            }
            let response = transport
                .client
                .request(parts.method, url)
                .headers(parts.headers)
                .send()
                .await
                .map_err(|_| transport_error("scoped HTTP request failed"))?;
            let status = response.status();
            check_read_response(
                status,
                response.headers(),
                range_request,
                listing_budget.is_some(),
                empty_read,
            )?;
            let headers = response.headers().clone();
            // SDK error XML is untrusted diagnostic input, never artifact data.
            // Bound it without interpreting or logging provider messages.
            let limit = if let Some(limit) = listing_budget {
                Some(limit)
            } else if empty_read && status.is_success() {
                Some(0)
            } else if status.is_success() {
                None
            } else {
                Some(1024 * 1024usize)
            };
            let successful_listing = listing_budget.is_some() && status.is_success();
            let body = response.bytes_stream().scan(limit, move |remaining, item| {
                let frame: Result<_, aws_smithy_runtime_api::box_error::BoxError> = match item {
                    Ok(bytes) if remaining.is_none_or(|limit| bytes.len() <= limit) => {
                        if let Some(limit) = remaining {
                            *limit -= bytes.len();
                        }
                        Ok(http_body::Frame::data(bytes))
                    }
                    Ok(_) if successful_listing => {
                        Err(Box::new(super::list_xml::ListingByteBudgetExceeded))
                    }
                    Ok(_) => {
                        Err(std::io::Error::other("error response byte bound exceeded").into())
                    }
                    Err(_) => Err(std::io::Error::other("response stream failed").into()),
                };
                futures::future::ready(Some(frame))
            });
            let mut response = http::Response::builder()
                .status(status)
                .body(SdkBody::from_body_1_x(StreamBody::new(body)))
                .map_err(|_| transport_error("invalid HTTP response"))?;
            *response.headers_mut() = headers;
            response
                .try_into()
                .map_err(|_| transport_error("invalid SDK response"))
        })
    }
}

/// Request signing identity for one reader.
pub(super) enum Identity {
    Anonymous,
    /// Explicit request-scoped credentials; never cached or refreshed.
    Static(Credentials),
    /// An ambient provider. The SDK's default identity cache refreshes it, and
    /// keeps the last credentials of an instance role when a refresh fails.
    Provider(aws_credential_types::provider::SharedCredentialsProvider),
}

pub(super) fn build(
    config: &S3ReaderConfig,
    endpoint: &url::Url,
    client: reqwest::Client,
    credentials: Identity,
) -> aws_sdk_s3::Client {
    // The SDK can trace access-key IDs before transport header redaction. Scope
    // construction and each future/body poll; never replace a global subscriber.
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        let url = match config.addressing {
            S3Addressing::Path => format!(
                "{}/{}",
                endpoint.as_str().trim_end_matches('/'),
                config.bucket
            ),
            S3Addressing::VirtualHosted => endpoint.as_str().trim_end_matches('/').to_owned(),
        };
        let mut sdk = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::v2026_12_14())
            .region(Region::new(config.region.clone()))
            .endpoint_resolver(FixedEndpoint {
                url,
                bucket: config.bucket.clone(),
            })
            .force_path_style(matches!(config.addressing, S3Addressing::Path))
            .disable_s3_express_session_auth(true)
            .disable_multi_region_access_points(true)
            // The caller owns the sole operation/transfer budget, including
            // slow-body stalls; do not introduce the SDK's default 5s policy.
            .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
            .http_client(ScopedTransport {
                client,
                origin: endpoint.clone(),
            })
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(config.operation_timeout)
                    .disable_read_timeout()
                    .build(),
            )
            .retry_config(RetryConfig::disabled())
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired);
        sdk = match credentials {
            Identity::Static(credentials) => sdk
                .identity_cache(IdentityCache::no_cache())
                .credentials_provider(ExplicitProvider(credentials)),
            Identity::Provider(provider) => sdk.credentials_provider(provider),
            Identity::Anonymous => sdk
                .identity_cache(IdentityCache::no_cache())
                .allow_no_auth(),
        };
        aws_sdk_s3::Client::from_conf(sdk.build())
    })
}

pub(super) async fn scoped<F: std::future::Future>(future: F) -> F::Output {
    future
        .with_subscriber(tracing::subscriber::NoSubscriber::default())
        .await
}
pub(super) fn body_stream(
    body: ByteStream,
) -> BoxStream<'static, Result<bytes::Bytes, S3ReaderError>> {
    futures::stream::try_unfold(body, |mut body| async move {
        scoped(async {
            body.try_next()
                .await
                .map(|bytes| bytes.map(|bytes| (bytes, body)))
                .map_err(|_| protocol_failure())
        })
        .await
    })
    .boxed()
}
pub(super) fn protocol_failure() -> S3ReaderError {
    S3ReaderError::Protocol("S3 request or response failed".into())
}
pub(super) fn prefix_error<E>(error: SdkError<E, HttpResponse>) -> super::S3PrefixError
where
    E: std::error::Error + ProvideErrorMetadata + 'static,
{
    let mut cause = std::error::Error::source(&error);
    while let Some(source) = cause {
        if source.is::<super::list_xml::ListingByteBudgetExceeded>() {
            return super::S3PrefixError::Incomplete("XML byte bound exhausted");
        }
        cause = source.source();
    }
    protocol_error(error).into()
}

/// Classify a failed SDK call from its HTTP status, the store's documented
/// error code and the `x-amz-bucket-region` header. Provider message text is
/// never read; unrecognized failures keep the generic protocol error.
pub(super) fn protocol_error<E>(error: SdkError<E, HttpResponse>) -> S3ReaderError
where
    E: ProvideErrorMetadata,
{
    let status = error
        .raw_response()
        .map(|response| response.status().as_u16());
    let region = error
        .raw_response()
        .and_then(|response| response.headers().get("x-amz-bucket-region"))
        .filter(|region| super::source::valid_region_name(region))
        .map(str::to_owned);
    classify(status, error.code(), region)
}

pub(super) fn classify(
    status: Option<u16>,
    code: Option<&str>,
    region: Option<String>,
) -> S3ReaderError {
    use super::S3RefusalReason as Reason;
    let refused = S3ReaderError::Refused;
    match (status, code) {
        (Some(412), _) => S3ReaderError::Changed,
        (_, Some("NoSuchBucket")) => refused(Reason::BucketNotFound),
        (Some(404), _) => S3ReaderError::Unavailable,
        (_, Some("RequestTimeTooSkewed")) => refused(Reason::ClockSkew),
        (
            _,
            Some("InvalidAccessKeyId" | "InvalidToken" | "ExpiredToken" | "TokenRefreshRequired"),
        ) => refused(Reason::InvalidCredentials),
        (_, Some("SignatureDoesNotMatch")) => refused(Reason::SignatureMismatch),
        (
            _,
            Some(
                "PermanentRedirect"
                | "AuthorizationHeaderMalformed"
                | "IllegalLocationConstraintException",
            ),
        )
        | (Some(301 | 307), _) => refused(Reason::WrongRegion { region }),
        // A 400 that names another bucket region is a signing-region mismatch.
        (Some(400), _) if region.is_some() => refused(Reason::WrongRegion { region }),
        (_, Some("SlowDown" | "ServiceUnavailable" | "Throttling" | "RequestLimitExceeded"))
        | (Some(429 | 503), _) => refused(Reason::Throttled),
        (_, Some("AccessDenied" | "AllAccessDisabled" | "AccountProblem")) | (Some(403), _) => {
            refused(Reason::AccessDenied)
        }
        _ => protocol_failure(),
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;
    use crate::acquisition::S3RefusalReason as Reason;

    #[test]
    fn documented_codes_and_statuses_become_actionable_reasons() {
        let reason = |status, code, region: Option<&str>| match classify(
            status,
            code,
            region.map(str::to_owned),
        ) {
            S3ReaderError::Refused(reason) => Some(reason),
            _ => None,
        };
        assert_eq!(reason(Some(403), None, None), Some(Reason::AccessDenied));
        assert_eq!(
            reason(Some(403), Some("RequestTimeTooSkewed"), None),
            Some(Reason::ClockSkew)
        );
        assert_eq!(
            reason(Some(403), Some("InvalidAccessKeyId"), None),
            Some(Reason::InvalidCredentials)
        );
        assert_eq!(
            reason(Some(403), Some("SignatureDoesNotMatch"), None),
            Some(Reason::SignatureMismatch)
        );
        assert_eq!(
            reason(Some(301), None, Some("eu-west-1")),
            Some(Reason::WrongRegion {
                region: Some("eu-west-1".into())
            })
        );
        assert_eq!(
            reason(Some(400), Some("AuthorizationHeaderMalformed"), None),
            Some(Reason::WrongRegion { region: None })
        );
        assert_eq!(
            reason(Some(404), Some("NoSuchBucket"), None),
            Some(Reason::BucketNotFound)
        );
        assert_eq!(
            reason(Some(503), Some("SlowDown"), None),
            Some(Reason::Throttled)
        );
        assert!(matches!(
            classify(Some(404), Some("NoSuchKey"), None),
            S3ReaderError::Unavailable
        ));
        assert!(matches!(
            classify(Some(412), None, None),
            S3ReaderError::Changed
        ));
        assert!(matches!(
            classify(Some(500), Some("InternalError"), None),
            S3ReaderError::Protocol(_)
        ));
    }
}

/// Retain the reader's prior exact-key path rules without a storage backend.
#[derive(Clone)]
pub(super) struct Path(String);
impl Path {
    pub(super) fn parse(path: &str) -> Result<Self, ()> {
        let stripped = path.strip_prefix('/').unwrap_or(path);
        if stripped.is_empty() {
            return Ok(Self(String::new()));
        }
        let stripped = stripped.strip_suffix('/').unwrap_or(stripped);
        if stripped.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || part.chars().any(|c| c.is_ascii_control())
        }) {
            return Err(());
        }
        Ok(Self(stripped.to_owned()))
    }
}
impl AsRef<str> for Path {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
