//! What the owner chose for network access, and where it is saved.

use super::certificate::{Certificate, CheckedCertificate};
pub(crate) use crate::contract::Encryption;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// The settings file's name, in the launcher data's `metadata` directory.
pub(super) const SETTINGS_FILE: &str = "network_endpoint.json";
const SETTINGS_VERSION: u32 = 1;
/// More names than a computer has; bounds the certificate.
const MAX_HOST_NAMES: usize = 32;
/// The name Docker gives the computer its containers run on.
pub(super) const DOCKER_HOST_NAME: &str = "host.docker.internal";

/// Where to listen, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listen {
    /// The interface the address was chosen on.
    pub(super) interface: String,
    pub(super) address: IpAddr,
    pub(super) port: u16,
    pub(super) encryption: Encryption,
    /// Names besides the address that clients use for this computer.
    #[serde(default)]
    pub(super) host_names: Vec<String>,
}

impl Listen {
    /// Check what does not depend on this computer's networks, and write the
    /// names in one way.
    pub(super) fn validated(mut self) -> Result<Self, String> {
        if self.port == 0 {
            return Err(
                "choose a port from 1 to 65535; Pumas does not pick one, because clients keep it"
                    .into(),
            );
        }
        if self.address.is_unspecified() {
            return Err(format!(
                "{} means every network of this computer; choose one address",
                self.address
            ));
        }
        if self.interface.is_empty() {
            return Err("the interface of the address is missing".into());
        }
        let mut names = Vec::new();
        for name in &self.host_names {
            let name = host_name(name)?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if names.len() > MAX_HOST_NAMES {
            return Err(format!("at most {MAX_HOST_NAMES} host names can be set"));
        }
        self.host_names = names;
        Ok(self)
    }

    /// Every host a request may name, in the form [`requested_host`] gives.
    pub(super) fn hosts(&self) -> Vec<String> {
        let mut hosts = vec![self.address.to_string()];
        if self.address.is_loopback() {
            hosts.push("localhost".into());
        }
        hosts.push(DOCKER_HOST_NAME.into());
        hosts.extend(self.host_names.iter().cloned());
        hosts
    }

    /// The host for clients to use: the address, or the first of its names that
    /// `certificate` is for when it is not for the address.
    pub(super) fn client_host(&self, certificate: Option<&CheckedCertificate>) -> String {
        let address = self.address.to_string();
        let certificate = certificate.filter(|_| self.encryption == Encryption::Tls);
        match certificate {
            Some(certificate) if !certificate.covers(&address) => {
                let mut names = self.host_names.iter();
                names
                    .find(|name| certificate.covers(name))
                    .cloned()
                    .unwrap_or(address)
            }
            _ => address,
        }
    }

    pub(super) fn base_url(&self, host: &str) -> String {
        let scheme = match self.encryption {
            Encryption::Tls => "https",
            Encryption::None => "http",
        };
        let place = match host.parse::<IpAddr>() {
            Ok(address) => std::net::SocketAddr::new(address, self.port).to_string(),
            Err(_) => format!("{host}:{}", self.port),
        };
        format!("{scheme}://{place}/v1")
    }
}

/// A host name or address the owner entered, in the form requests are
/// compared in.
fn host_name(name: &str) -> Result<String, String> {
    let refused = || {
        Err(format!(
            "{name:?} is not a host name or address; enter it without a scheme, port or path"
        ))
    };
    let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Ok(address) = name
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        return if address.is_unspecified() {
            refused()
        } else {
            Ok(address.to_string())
        };
    }
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    // The last label of a name is never a number (that is an address).
    let numeric_end = name
        .rsplit('.')
        .next()
        .is_some_and(|last| last.bytes().all(|byte| byte.is_ascii_digit()));
    if name.len() > 253 || numeric_end || !name.split('.').all(label) {
        return refused();
    }
    Ok(name)
}

/// The host of a `Host` header, in the form [`Listen::hosts`] has; `None` for
/// one that is not `host` or `host:port`.
pub(super) fn requested_host(header: &str) -> Option<String> {
    let port = |port: &str| !port.is_empty() && port.parse::<u16>().is_ok();
    let host = if let Some(rest) = header.strip_prefix('[') {
        let (address, rest) = rest.split_once(']')?;
        match rest.strip_prefix(':') {
            Some(number) if port(number) => {}
            None if rest.is_empty() => {}
            _ => return None,
        }
        address.parse::<std::net::Ipv6Addr>().ok()?;
        address
    } else {
        match header.split_once(':') {
            Some((host, number)) if port(number) => host,
            Some(_) => return None,
            None => header,
        }
    };
    host_name(host).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    version: u32,
    #[serde(default)]
    pub(super) enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) listen: Option<Listen>,
    /// The certificate in use, without its private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) certificate: Option<Certificate>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            enabled: false,
            listen: None,
            certificate: None,
        }
    }
}

/// The saved settings. A file that cannot be read is kept as it is: network
/// access is then off, and no change is accepted.
pub(super) struct SavedSettings {
    path: PathBuf,
    current: Result<Settings, String>,
}

impl SavedSettings {
    pub(super) fn open(metadata_dir: &Path) -> Self {
        let path = metadata_dir.join(SETTINGS_FILE);
        let current = pumas_library::metadata::atomic_read_json::<Settings>(&path)
            .map_err(|error| error.to_string())
            .and_then(|saved| {
                let settings = saved.unwrap_or_default();
                if settings.version != SETTINGS_VERSION {
                    return Err(format!("it is version {}", settings.version));
                }
                let listen = settings.listen.map(Listen::validated).transpose()?;
                Ok(Settings { listen, ..settings })
            })
            .map_err(|reason| {
                format!(
                    "the network access settings at {} cannot be read: {reason}. Move the file away to start again",
                    path.display()
                )
            });
        Self { path, current }
    }

    pub(super) fn current(&self) -> Result<&Settings, String> {
        self.current.as_ref().map_err(Clone::clone)
    }

    /// Save a change, then use it. One that fails to save changes nothing.
    pub(super) fn save(&mut self, settings: Settings) -> Result<(), String> {
        let current = self.current()?;
        if *current != settings {
            pumas_library::metadata::atomic_write_json(&self.path, &settings, false)
                .map_err(|error| format!("the network access settings cannot be saved: {error}"))?;
            self.current = Ok(settings);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(names: &[&str]) -> Listen {
        Listen {
            interface: "eth0".into(),
            address: "192.168.1.2".parse().unwrap(),
            port: 9400,
            encryption: Encryption::Tls,
            host_names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn names_are_written_in_one_way_and_wrong_ones_are_refused() {
        let names = listen(&["Desk.Local.", "desk.local", "10.0.0.7", "[FD00::1]"])
            .validated()
            .unwrap()
            .host_names;
        assert_eq!(names, ["desk.local", "10.0.0.7", "fd00::1"]);
        for name in [
            "", "*", "*.local", "http://a", "a:1", "a/b", "a b", "a..b", "-a", "0.0.0.0", "1.2.3",
            "a@b",
        ] {
            assert!(listen(&[name]).validated().is_err(), "{name:?}");
        }
    }

    #[test]
    fn a_port_and_one_address_must_be_chosen() {
        let reason = |change: fn(&mut Listen)| {
            let mut listen = listen(&[]);
            change(&mut listen);
            listen.validated().unwrap_err()
        };
        assert!(reason(|listen| listen.port = 0).contains("port"));
        for address in ["0.0.0.0", "::"] {
            let mut listen = listen(&[]);
            listen.address = address.parse().unwrap();
            assert!(listen
                .validated()
                .unwrap_err()
                .contains("choose one address"));
        }
    }

    #[test]
    fn a_host_header_is_read_strictly() {
        for (header, host) in [
            ("192.168.1.2:9400", Some("192.168.1.2")),
            ("192.168.1.2", Some("192.168.1.2")),
            ("DESK.local:9400", Some("desk.local")),
            ("desk.local.", Some("desk.local")),
            ("[fd00::1]:9400", Some("fd00::1")),
            ("[FD00:0::1]", Some("fd00::1")),
            ("fd00::1", None),
            ("", None),
            ("a:b", None),
            ("a:", None),
            ("a:99999", None),
            ("user@192.168.1.2", None),
            ("192.168.1.2:9400:1", None),
            ("192.168.1.2/x", None),
            ("[192.168.1.2]", None),
            ("192.168.1.2 evil", None),
        ] {
            assert_eq!(requested_host(header).as_deref(), host, "{header:?}");
        }
    }

    #[test]
    fn settings_that_cannot_be_read_are_kept_and_not_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        for text in ["{", r#"{"version": 9}"#, r#"{"version": 1, "extra": 1}"#] {
            std::fs::write(&path, text).unwrap();
            let mut saved = SavedSettings::open(dir.path());
            assert!(saved.current().unwrap_err().contains(SETTINGS_FILE));
            assert!(saved.save(Settings::default()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn saved_settings_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut saved = SavedSettings::open(dir.path());
        assert_eq!(saved.current().unwrap(), &Settings::default());
        let settings = Settings {
            enabled: true,
            listen: Some(listen(&["desk.local"])),
            ..Settings::default()
        };
        saved.save(settings.clone()).unwrap();
        assert_eq!(
            SavedSettings::open(dir.path()).current().unwrap(),
            &settings
        );
    }
}
