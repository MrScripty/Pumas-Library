//! Reading files from addresses that an untrusted document names.
//!
//! A model card can name any address, so each request is checked the way a
//! browser would not: only `http` and `https`, and only public internet
//! addresses. The check applies to the addresses a name resolves to, the
//! connection is made to exactly those, and every redirect is checked again,
//! so a card cannot make Pumas talk to loopback, private or link-local
//! addresses. A public address that belongs to this computer or its network,
//! as with IPv6, looks like any other; the card's author never sees what it
//! answered.

use crate::models::ModelCardAssetMissingCode;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderValue, AUTHORIZATION, LOCATION};
use reqwest::StatusCode;
#[cfg(test)]
use std::net::SocketAddr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;
use url::{Host, Url};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// A server that sends nothing for this long has stopped.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The redirect limit browsers and `reqwest` settle near.
const MAX_REDIRECTS: usize = 10;

/// Why a file was not read, for the card's placeholder and the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchRefusal {
    pub code: ModelCardAssetMissingCode,
    pub message: String,
}

impl FetchRefusal {
    pub(crate) fn new(code: ModelCardAssetMissingCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Hugging Face's address and, when the user has one, their access token as
/// an `Authorization` value.
#[derive(Clone)]
pub(crate) struct HubAccess {
    pub base: Url,
    pub authorization: Option<HeaderValue>,
}

impl HubAccess {
    pub(crate) fn new(base: &str, authorization: Option<&str>) -> crate::Result<Self> {
        let invalid = |message: String| crate::PumasError::Validation {
            field: "huggingface".into(),
            message,
        };
        Ok(Self {
            base: Url::parse(base).map_err(|error| invalid(error.to_string()))?,
            authorization: authorization
                .map(|value| {
                    let mut value = HeaderValue::from_str(value)
                        .map_err(|_| invalid("The saved access token is not valid".into()))?;
                    value.set_sensitive(true);
                    Ok::<_, crate::PumasError>(value)
                })
                .transpose()?,
        })
    }

    pub(crate) fn anonymous(base: &str) -> crate::Result<Self> {
        Self::new(base, None)
    }

    /// The header to send to `url`: only for the model's own repository, and
    /// only to Hugging Face itself over the scheme and port it is known by.
    /// A redirect to a storage server gets none.
    fn authorization_for(&self, url: &Url, own_repository: bool) -> Option<&HeaderValue> {
        self.authorization
            .as_ref()
            .filter(|_| own_repository && url.origin() == self.base.origin())
    }
}

/// Which addresses may be connected to.
#[derive(Debug, Clone)]
enum AddressPolicy {
    Public,
    /// Public addresses and the listed fixture servers.
    #[cfg(test)]
    PublicAnd(Arc<std::collections::HashSet<SocketAddr>>),
}

impl AddressPolicy {
    /// Only the fixture policy looks at the port.
    #[cfg_attr(not(test), allow(unused_variables))]
    fn allows(&self, ip: IpAddr, port: Option<u16>) -> bool {
        match self {
            Self::Public => is_public(ip),
            #[cfg(test)]
            Self::PublicAnd(servers) => {
                is_public(ip)
                    || port.is_some_and(|port| servers.contains(&SocketAddr::new(ip, port)))
            }
        }
    }
}

/// Whether an address is on the public internet: not this computer, its
/// networks, or a range set aside for special use (IANA registries).
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        // A network without IPv4 reaches it through this prefix.
        let [.., a, b, c, d] = ip.octets();
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }
    // Global unicast, without the blocks that tunnel to other addresses or
    // are kept for protocols and documentation.
    (0x2000..=0x3fff).contains(&segments[0])
        && !(segments[0] == 0x2001 && segments[1] < 0x0200)
        && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
        && segments[0] != 0x2002
        && !(segments[0] == 0x3fff && segments[1] < 0x1000)
}

/// The error a name that leads to a non-public address resolves with.
#[derive(Debug)]
struct NotPublic;

impl std::fmt::Display for NotPublic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the address is not on the public internet")
    }
}

impl std::error::Error for NotPublic {}

/// Resolves names and hands the connection only addresses that pass, so what
/// was checked is what is connected to.
struct CheckedResolver(AddressPolicy);

impl Resolve for CheckedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = self.0.clone();
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .collect::<Vec<_>>();
            let any = !found.is_empty();
            let allowed = found
                .into_iter()
                .filter(|address| policy.allows(address.ip(), None))
                .collect::<Vec<_>>();
            if any && allowed.is_empty() {
                return Err(Box::new(NotPublic) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// Reads files from the public internet for display with a model card.
#[derive(Clone)]
pub(crate) struct PublicFetcher {
    client: reqwest::Client,
    policy: AddressPolicy,
    hub: HubAccess,
}

/// A file being received.
pub(crate) struct OpenedFile {
    response: reqwest::Response,
    /// The size the server gives, which it may not keep to.
    pub declared_bytes: Option<u64>,
}

impl PublicFetcher {
    pub(crate) fn new(hub: HubAccess) -> crate::Result<Self> {
        Self::with_policy(hub, AddressPolicy::Public)
    }

    /// Also reaches the given loopback fixture servers.
    #[cfg(test)]
    pub(crate) fn with_fixtures(
        hub: HubAccess,
        servers: impl IntoIterator<Item = SocketAddr>,
    ) -> Self {
        Self::with_policy(
            hub,
            AddressPolicy::PublicAnd(Arc::new(servers.into_iter().collect())),
        )
        .unwrap()
    }

    fn with_policy(hub: HubAccess, policy: AddressPolicy) -> crate::Result<Self> {
        let client = reqwest::Client::builder()
            // A proxy would look names up itself, past the address check.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(CheckedResolver(policy.clone())))
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            .referer(false)
            .user_agent("pumas-library/1.0")
            .build()
            .map_err(|error| {
                crate::PumasError::Other(format!("The card media client could not start: {error}"))
            })?;
        Ok(Self {
            client,
            policy,
            hub,
        })
    }

    /// Request `url` and follow its redirects, each checked like the first.
    /// `own_repository` says the file belongs to the model's repository, for
    /// which Hugging Face may need the user's token.
    pub(crate) async fn open(
        &self,
        url: &Url,
        own_repository: bool,
    ) -> Result<OpenedFile, FetchRefusal> {
        let mut url = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            url = self.checked(url)?;
            let mut request = self.client.get(url.clone());
            if let Some(authorization) = self.hub.authorization_for(&url, own_repository) {
                request = request.header(AUTHORIZATION, authorization);
            }
            let response = request
                .send()
                .await
                .map_err(|error| transport_refusal(&error))?;
            let status = response.status();
            if status.is_redirection() {
                let next = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|location| location.to_str().ok())
                    .and_then(|location| url.join(location).ok());
                match next {
                    Some(next) => {
                        url = next;
                        continue;
                    }
                    None => return Err(status_refusal(status)),
                }
            }
            if status != StatusCode::OK {
                return Err(status_refusal(status));
            }
            return Ok(OpenedFile {
                declared_bytes: response.content_length(),
                response,
            });
        }
        Err(FetchRefusal::new(
            ModelCardAssetMissingCode::Unreachable,
            "The address redirects too many times",
        ))
    }

    fn checked(&self, mut url: Url) -> Result<Url, FetchRefusal> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(FetchRefusal::new(
                ModelCardAssetMissingCode::UnsupportedAddress,
                "The address leads to something other than a web address",
            ));
        }
        // A name is checked when it is resolved.
        let literal = match url.host() {
            Some(Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
            _ => None,
        };
        if literal.is_some_and(|ip| !self.policy.allows(ip, url.port_or_known_default())) {
            return Err(blocked());
        }
        // Credentials in a card's address are not sent anywhere.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Ok(url)
    }
}

impl OpenedFile {
    /// The next bytes, or `None` at the end.
    pub(crate) async fn next(&mut self) -> Result<Option<bytes::Bytes>, FetchRefusal> {
        self.response
            .chunk()
            .await
            .map_err(|error| transport_refusal(&error))
    }
}

fn blocked() -> FetchRefusal {
    FetchRefusal::new(
        ModelCardAssetMissingCode::BlockedAddress,
        "Pumas fetches card files only from the public internet, and this address is not on it",
    )
}

fn status_refusal(status: StatusCode) -> FetchRefusal {
    let (code, message) = match status {
        StatusCode::NOT_FOUND | StatusCode::GONE => (
            ModelCardAssetMissingCode::NotFound,
            "The file is no longer at its address".to_owned(),
        ),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => (
            ModelCardAssetMissingCode::AccessRefused,
            format!(
                "The server refused access to the file (HTTP {})",
                status.as_u16()
            ),
        ),
        _ => (
            ModelCardAssetMissingCode::Unreachable,
            format!("The server answered HTTP {}", status.as_u16()),
        ),
    };
    FetchRefusal::new(code, message)
}

/// The reason without the address, which the caller shows beside it.
fn transport_refusal(error: &reqwest::Error) -> FetchRefusal {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        if current.is::<NotPublic>() {
            return blocked();
        }
        source = current.source();
    }
    let message = if error.is_timeout() {
        "The server did not answer in time"
    } else if error.is_connect() {
        "The server could not be reached"
    } else {
        "The connection broke off"
    };
    FetchRefusal::new(ModelCardAssetMissingCode::Unreachable, message)
}

#[cfg(test)]
#[path = "public_fetch_tests.rs"]
pub(crate) mod tests;
