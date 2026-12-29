//! A `direct_download` source: ready-made executables in one https directory
//! of the publisher's site, always its newest version, beside a checksum
//! file.
//!
//! The checksum file comes from the same site as the executable. Checking
//! against it refuses a damaged or half-replaced download; it cannot tell
//! that the site itself was taken over. HTTPS ties both to the declared
//! host, and no redirect leaves it.
//!
//! The site replaces its files when it moves to a new version. A download
//! that does not match is therefore checked against the checksum file as it
//! is then, and fetched once more if that file changed.

use super::{fail, parse_checksums, publish_blocking};
use crate::executable_installs::{clean_version, hex_lower, NewInstall};
use crate::source_build::{self, BuildStage, SourceBuildError, SourceBuildReceipt};
use futures::StreamExt;
use pumas_library::config::NetworkConfig;
use pumas_library::plugins::manifest::{
    InstallerStrategy, Release, ReleaseSource, ReleaseSourceKind, Variant,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use url::Url;

/// The most of a checksum file that is read: several hundred entries, where
/// a site lists one per platform.
const MAX_CHECKSUMS_BYTES: u64 = 64 * 1024;
/// The most of one license or notice file that is read. They are plain text;
/// Community Tokens' notices are 0.2 MB.
const MAX_NOTICE_BYTES: u64 = 8 * 1024 * 1024;
/// The most of an executable that is read. The site states no size Pumas
/// could check, so this only keeps an endless answer from filling the disk;
/// ct-agent is 8 MB.
const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;
/// How long one file may take altogether, on top of the limit on silence
/// ([`NetworkConfig::GITHUB_API_STALL_TIMEOUT`]): an answer that trickles
/// for ever ends, and ct-agent arrives within it at 5 KB a second.
const FILE_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// Redirects followed within the site.
const MAX_REDIRECTS: usize = 5;

/// What a `direct_download` install of one variant needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDownloadSpec {
    /// The https directory the files are in, ending in `/`.
    pub base: Url,
    /// The file this variant installs.
    pub asset: String,
    /// The executable's file name in the install.
    pub entry: String,
    /// The site's checksum file.
    pub checksums: String,
    /// The response header that names the version the site offers.
    pub version_header: Option<String>,
    /// License and notice files kept beside the executable.
    pub notices: Vec<String>,
    /// Makes the installed executable print its version.
    pub version_args: Vec<String>,
}

impl DirectDownloadSpec {
    /// The spec of `variant`, which installs from `source`.
    pub fn from_variant(
        release: &Release,
        source: &ReleaseSource,
        variant: &Variant,
        entry: &str,
    ) -> Result<Self, String> {
        if source.kind != ReleaseSourceKind::DirectDownload
            || source.installer != InstallerStrategy::ReleaseBinary
        {
            return Err(format!(
                "source {} is not a direct_download installed by release_binary",
                source.id
            ));
        }
        let missing = |what: &str| format!("source {} names no {what}", source.id);
        let base = source
            .base_url
            .as_deref()
            .ok_or_else(|| missing("baseUrl"))?;
        let base = Url::parse(base).map_err(|error| format!("{base:?} is not a URL: {error}"))?;
        if !address_allowed(&base) {
            return Err(format!("{base} is not an https address"));
        }
        Ok(Self {
            base,
            asset: variant
                .asset
                .clone()
                .ok_or_else(|| format!("variant {} names no file", variant.id))?,
            entry: entry.to_owned(),
            checksums: source
                .checksums
                .clone()
                .ok_or_else(|| missing("checksum file"))?,
            version_header: source.version_header.clone(),
            notices: source.notices.clone(),
            version_args: release.version_args.clone(),
        })
    }

    /// The host the files come from, for a message.
    pub fn host(&self) -> &str {
        self.base.host_str().unwrap_or("the site")
    }

    /// The address of `name`, which must stay in the site's directory.
    fn address(&self, name: &str) -> Result<Url, String> {
        self.base
            .join(name)
            .ok()
            .filter(|url| {
                !name.is_empty()
                    && same_site(url, &self.base)
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path().strip_prefix(self.base.path()) == Some(name)
            })
            .ok_or_else(|| format!("{name:?} is not a file of {}", self.base))
    }
}

/// HTTPS, or plain HTTP to this computer in tests, whose servers have no
/// certificate.
fn address_allowed(url: &Url) -> bool {
    url.scheme() == "https" || (cfg!(any(test, feature = "test-support")) && is_loopback(url))
}

fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http" && url.host_str() == Some("127.0.0.1")
}

fn same_site(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

/// What the site offers now for one variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The SHA-256 its checksum file lists for the variant's file.
    pub sha256: String,
    /// The version its version header names, if it does. The site's word:
    /// the installed executable is asked itself.
    pub version: Option<String>,
    /// Where the file is.
    pub url: String,
    sums: BTreeMap<String, String>,
}

/// Ask the site what it offers.
pub async fn offer(spec: &DirectDownloadSpec) -> Result<Offer, String> {
    read_offer(&client(spec)?, spec).await
}

fn client(spec: &DirectDownloadSpec) -> Result<reqwest::Client, String> {
    let site = spec.base.clone();
    reqwest::Client::builder()
        .connect_timeout(NetworkConfig::GITHUB_API_CONNECT_TIMEOUT)
        .read_timeout(NetworkConfig::GITHUB_API_STALL_TIMEOUT)
        .timeout(FILE_DEADLINE)
        .user_agent("pumas-library")
        .https_only(spec.base.scheme() == "https")
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if same_site(attempt.url(), &site) {
                attempt.follow()
            } else {
                let host = attempt.url().host_str().unwrap_or_default().to_owned();
                attempt.error(format!("a redirect to {host} is not followed"))
            }
        }))
        .build()
        .map_err(|error| format!("the download client cannot start: {error}"))
}

/// An error and what caused it: reqwest's own text leaves out the reason a
/// connection or redirect failed.
fn explained(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

async fn get(
    client: &reqwest::Client,
    spec: &DirectDownloadSpec,
    name: &str,
) -> Result<reqwest::Response, String> {
    let url = spec.address(name)?;
    let response = client
        .get(url.clone())
        // The site replaces its files in place; an older copy of one would
        // not match the other.
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|error| format!("{url} cannot be read: {}", explained(&error.without_url())))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} cannot be read: the site answered {status}"));
    }
    Ok(response)
}

/// Hand each piece of a response to `take`, up to `limit` bytes.
async fn read_body(
    response: reqwest::Response,
    name: &str,
    limit: u64,
    cancel: Option<&AtomicBool>,
    mut take: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let too_large = || format!("{name} is larger than {limit} bytes, so it was not read");
    if response.content_length().is_some_and(|size| size > limit) {
        return Err(too_large());
    }
    let mut read = 0u64;
    let mut body = response.bytes_stream();
    while let Some(piece) = body.next().await {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::SeqCst)) {
            return Err("the install was cancelled".into());
        }
        let piece = piece.map_err(|error| {
            format!(
                "the download of {name} broke off after {read} bytes: {}",
                explained(&error.without_url())
            )
        })?;
        read += piece.len() as u64;
        if read > limit {
            return Err(too_large());
        }
        take(&piece)?;
    }
    Ok(())
}

async fn read_offer(client: &reqwest::Client, spec: &DirectDownloadSpec) -> Result<Offer, String> {
    let response = get(client, spec, &spec.checksums).await?;
    let version = spec
        .version_header
        .as_deref()
        .and_then(|header| response.headers().get(header))
        .and_then(|value| value.to_str().ok())
        .and_then(clean_version);
    let mut file = Vec::new();
    read_body(
        response,
        &spec.checksums,
        MAX_CHECKSUMS_BYTES,
        None,
        |piece| {
            file.extend_from_slice(piece);
            Ok(())
        },
    )
    .await?;
    let sums = parse_checksums(&spec.checksums, &file)?;
    let sha256 = sums.get(&spec.asset).cloned().ok_or_else(|| {
        format!(
            "{} of {} does not list {}, so it cannot be checked",
            spec.checksums,
            spec.host(),
            spec.asset
        )
    })?;
    Ok(Offer {
        sha256,
        version,
        url: spec.address(&spec.asset)?.into(),
        sums,
    })
}

/// Download `name` to `to` and return its SHA-256.
async fn download(
    client: &reqwest::Client,
    spec: &DirectDownloadSpec,
    name: &str,
    to: &Path,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let response = get(client, spec, name).await?;
    let kept = |error: std::io::Error| format!("{name} cannot be written: {error}");
    let mut file = std::fs::File::create(to).map_err(kept)?;
    let mut hasher = Sha256::new();
    read_body(response, name, limit, Some(cancel), |piece| {
        hasher.update(piece);
        file.write_all(piece).map_err(kept)
    })
    .await?;
    file.sync_all().map_err(kept)?;
    Ok(hex_lower(&hasher.finalize()))
}

/// Install what the site offers now under `install_root`. An install that
/// already is the offered file is kept as it is. `scratch` is a directory
/// this install owns; it is removed afterwards. `cancel` is checked during
/// the download; `progress` hears each of [`super::STAGES`] as it starts.
pub async fn install(
    spec: &DirectDownloadSpec,
    install_root: &Path,
    scratch: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(BuildStage),
) -> Result<SourceBuildReceipt, SourceBuildError> {
    progress(BuildStage::ResolveRef);
    let resolve = |reason| fail(BuildStage::ResolveRef, reason);
    let client = client(spec).map_err(resolve)?;
    let first = read_offer(&client, spec).await.map_err(resolve)?;
    if let Ok(Some(current)) = source_build::installed(install_root) {
        if current.sha256 == first.sha256 {
            return Ok(current);
        }
    }
    let io =
        |error: std::io::Error| fail(BuildStage::Fetch, format!("the install failed: {error}"));
    let _ = std::fs::remove_dir_all(scratch);
    std::fs::create_dir_all(scratch).map_err(io)?;
    progress(BuildStage::Fetch);
    let fetched = match fetch(&client, spec, first, scratch, cancel).await {
        Ok((offer, downloaded)) => {
            let notices = notices(&client, spec, &offer, scratch, cancel).await;
            Ok((offer, downloaded, notices))
        }
        Err(reason) => Err(reason),
    };
    let result = match fetched {
        Err(reason) => Err(fail(BuildStage::Fetch, reason)),
        Ok(_) if cancel.load(Ordering::SeqCst) => {
            Err(fail(BuildStage::Fetch, "the install was cancelled"))
        }
        Ok((offer, downloaded, notices)) => {
            progress(BuildStage::Install);
            let new = NewInstall {
                install_root: install_root.to_owned(),
                id: offer.sha256.clone(),
                entry: spec.entry.clone(),
                from: downloaded,
                expected: Some(offer.sha256),
                version_args: spec.version_args.clone(),
                notices,
            };
            let asset = spec.asset.clone();
            publish_blocking(new, cancel, move |staged| SourceBuildReceipt {
                source: "download".into(),
                repo: String::new(),
                git_ref: String::new(),
                commit: String::new(),
                go_version: String::new(),
                go_mod_go: None,
                asset: Some(asset),
                url: Some(offer.url),
                version: staged.version.or(offer.version),
                sha256: staged.sha256,
                built_at: chrono::Utc::now().to_rfc3339(),
                executable: staged.executable,
            })
            .await
        }
    };
    let _ = std::fs::remove_dir_all(scratch);
    result
}

/// Download the executable `offer` lists and return the offer it matches.
async fn fetch(
    client: &reqwest::Client,
    spec: &DirectDownloadSpec,
    mut offer: Offer,
    scratch: &Path,
    cancel: &AtomicBool,
) -> Result<(Offer, PathBuf), String> {
    let to = scratch.join(&spec.asset);
    let (asset, sums, host) = (&spec.asset, &spec.checksums, spec.host());
    for _ in 0..2 {
        let sha256 = download(client, spec, asset, &to, MAX_EXECUTABLE_BYTES, cancel).await?;
        if sha256 == offer.sha256 {
            return Ok((offer, to));
        }
        let now = read_offer(client, spec).await?;
        if now.sha256 == sha256 {
            return Ok((now, to));
        }
        if now.sha256 == offer.sha256 {
            return Err(format!(
                "the {asset} from {host} has SHA-256 {sha256}, but {sums} there lists {}: the \
                 download is damaged, or the site's files do not match each other. It was not \
                 installed",
                offer.sha256
            ));
        }
        offer = now;
    }
    Err(format!(
        "{host} changed {asset} while it was being downloaded, twice. It was not installed; try \
         again in a few minutes"
    ))
}

/// The license and notice files, checked against the same checksum file. A
/// missing one does not hold up the executable: the license is shown with
/// its address before the install.
async fn notices(
    client: &reqwest::Client,
    spec: &DirectDownloadSpec,
    offer: &Offer,
    scratch: &Path,
    cancel: &AtomicBool,
) -> Vec<(String, PathBuf)> {
    let mut kept = Vec::new();
    for (index, name) in spec.notices.iter().enumerate() {
        let to = scratch.join(format!("notice-{index}"));
        let result = match offer.sums.get(name) {
            None => Err(format!("{} does not list it", spec.checksums)),
            Some(listed) => download(client, spec, name, &to, MAX_NOTICE_BYTES, cancel)
                .await
                .and_then(|sha256| {
                    if sha256 == *listed {
                        Ok(())
                    } else {
                        Err(format!(
                            "its SHA-256 is not the one {} lists",
                            spec.checksums
                        ))
                    }
                }),
        };
        match result {
            Ok(()) => kept.push((name.clone(), to)),
            Err(reason) => {
                tracing::warn!("{name} of {} is not kept: {reason}", spec.host());
            }
        }
    }
    kept
}

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;
