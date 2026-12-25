//! The only code that contacts a remote provider (ADR 0018 section 9).
//!
//! - The credential goes only to requests made here for the provider's own
//!   origin, and a redirect to another origin is never followed.
//! - No request names Pumas, the owner or the page before it: there is no
//!   `User-Agent`, no `Referer` and no cookie.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use url::Url;

use crate::network::client::error_chain;

/// Connecting may take this long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// An answer may go this long without a byte.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 5;
/// Guards memory against an endless answer. The largest list read when this
/// was written is under 2 MiB.
pub(super) const MAX_BODY: usize = 64 * 1024 * 1024;

pub(super) struct Reply {
    pub status: u16,
    /// When the provider says to ask again.
    pub retry_at: Option<DateTime<Utc>>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Clone)]
pub(super) struct Transport {
    client: reqwest::Client,
    /// For a gateway on this machine: a proxy would get the key unencrypted.
    here: reqwest::Client,
}

/// Whether `url` is on this machine.
pub(super) fn is_here(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

impl Transport {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            client: Self::client(reqwest::Client::builder())?,
            here: Self::client(reqwest::Client::builder().no_proxy())?,
        })
    }

    fn client(builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
        let same_origin = reqwest::redirect::Policy::custom(|attempt| {
            let from = attempt.previous().first().map(Url::origin);
            if from.as_ref() != Some(&attempt.url().origin()) {
                // Left as the answer, so its caller can say where it led.
                attempt.stop()
            } else if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        });
        builder
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            .redirect(same_origin)
            .referer(false)
            .build()
            .map_err(|error| format!("the HTTP client cannot start: {}", error_chain(&error)))
    }

    /// `Err` is why there is no answer, in words that hold no URL query and
    /// no header.
    pub async fn get(&self, url: Url, headers: HeaderMap) -> Result<Reply, String> {
        let host = url.host_str().unwrap_or_default().to_string();
        let failed = |error: reqwest::Error| {
            if error.is_connect() && error.is_timeout() {
                format!("connecting to {host} timed out")
            } else if error.is_timeout() {
                format!("{host} stopped answering")
            } else {
                format!("{host}: {}", error_chain(&error.without_url()))
            }
        };
        let client = if is_here(&url) {
            &self.here
        } else {
            &self.client
        };
        let mut response = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        if status.is_redirection() {
            let target = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| response.url().join(value).ok())
                .map_or_else(
                    || "another address".to_string(),
                    |url| url.origin().ascii_serialization(),
                );
            return Err(format!(
                "{host} redirected to {target}, which Pumas does not follow"
            ));
        }
        let retry_at = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| retry_time(value, Utc::now()));
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(format!(
                    "{host} sent more than {} MiB",
                    MAX_BODY / 1024 / 1024
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Reply {
            status: status.as_u16(),
            retry_at,
            body,
        })
    }
}

/// The longest wait taken from an answer. A server that sends a clock time
/// where seconds belong would otherwise stop every read for decades.
const LONGEST_WAIT: chrono::Duration = chrono::Duration::days(1);

/// `Retry-After` as seconds or an HTTP date.
fn retry_time(value: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let value = value.trim();
    let stated = match value.parse::<u32>() {
        Ok(seconds) => now.checked_add_signed(chrono::Duration::seconds(seconds.into()))?,
        Err(_) => DateTime::parse_from_rfc2822(value).ok()?.to_utc(),
    };
    Some(stated.min(now + LONGEST_WAIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        let now = DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            retry_time("90", now).unwrap().to_rfc3339(),
            "2026-12-25T10:01:30+00:00"
        );
        assert_eq!(
            retry_time("Fri, 25 Dec 2026 11:00:00 GMT", now)
                .unwrap()
                .to_rfc3339(),
            "2026-12-25T11:00:00+00:00"
        );
        assert_eq!(retry_time("soon", now), None);
        // A Unix time, and a date far ahead.
        for wrong in ["1798200000", "Fri, 25 Dec 2099 11:00:00 GMT"] {
            assert_eq!(retry_time(wrong, now), Some(now + LONGEST_WAIT));
        }
    }
}
