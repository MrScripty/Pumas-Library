//! The certificate of the encrypted listener: one Pumas makes, or one the
//! owner supplies (ADR 0020 section 2).
//!
//! The settings hold the certificate; its private key is only in the secret
//! store, and in memory while the listener runs.

use super::settings::Listen;
pub(crate) use crate::contract::CertificateSource;
use crate::server::ShutdownRequest;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use pumas_library::secret_store::{
    Secret, SecretKind, SecretStore, SecretStoreRefusal, SecretStoreStatus,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a certificate Pumas makes is valid. Some systems refuse a server
/// certificate that is valid for longer than 825 days.
const VALID_FOR: chrono::Duration = chrono::Duration::days(730);
/// For clients whose clock is behind.
const VALID_BEFORE: chrono::Duration = chrono::Duration::days(1);
/// Chains are a few certificates; bounds what an import reads.
const MAX_PEM_BYTES: usize = 256 * 1024;
/// Windows' credential store holds 2560 bytes for an entry, as UTF-16.
const WINDOWS_MAX_KEY_CHARS: usize = 1280;

/// A certificate, without its private key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Certificate {
    /// The account of its private key in the secret store.
    pub(super) id: String,
    pub(super) source: CertificateSource,
    /// The chain, the server's own certificate first.
    pub(super) pem: String,
}

/// A certificate that was read and checked.
pub(super) struct CheckedCertificate {
    chain: Vec<CertificateDer<'static>>,
    /// The certificates alone, written anew: text an owner supplies may hold
    /// more, such as the private key.
    pub(super) pem: String,
    /// SHA-256 of the server's own certificate, as `AB:CD:…`.
    pub(super) fingerprint: String,
    pub(super) not_before: chrono::DateTime<chrono::Utc>,
    pub(super) not_after: chrono::DateTime<chrono::Utc>,
    /// The hosts it is for, in the form `Listen::hosts` has; a wildcard as
    /// `*.name`.
    pub(super) hosts: Vec<String>,
}

impl CheckedCertificate {
    pub(super) fn read(pem: &str) -> Result<Self, String> {
        if pem.len() > MAX_PEM_BYTES {
            return Err("the certificate is too large".into());
        }
        let chain = CertificateDer::pem_slice_iter(pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "the certificate is not valid PEM text")?;
        let own = chain
            .first()
            .ok_or("the text holds no certificate; paste PEM text that begins with -----BEGIN CERTIFICATE-----")?;
        let (_, parsed) = x509_parser::parse_x509_certificate(own)
            .map_err(|_| "the certificate cannot be read")?;
        let time = |time: x509_parser::time::ASN1Time| {
            chrono::DateTime::from_timestamp(time.timestamp(), 0)
                .ok_or("the certificate's dates cannot be read")
        };
        let hosts = parsed
            .subject_alternative_name()
            .map_err(|_| "the names in the certificate cannot be read")?
            .map(|names| {
                names
                    .value
                    .general_names
                    .iter()
                    .filter_map(certified_host)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            pem: chain
                .iter()
                .map(|certificate| pem_text(certificate))
                .collect(),
            fingerprint: Sha256::digest(own)
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
            not_before: time(parsed.validity().not_before)?,
            not_after: time(parsed.validity().not_after)?,
            hosts,
            chain,
        })
    }

    pub(super) fn covers(&self, host: &str) -> bool {
        self.hosts.iter().any(|own| {
            own == host
                || own.strip_prefix("*.").is_some_and(|parent| {
                    host.parse::<IpAddr>().is_err()
                        && host.split_once('.').is_some_and(|(_, rest)| rest == parent)
                })
        })
    }

    /// Why it cannot be used now, by its dates.
    pub(super) fn not_valid_now(&self) -> Option<String> {
        let now = chrono::Utc::now();
        let day = |time: &chrono::DateTime<chrono::Utc>| time.format("%Y-%m-%d").to_string();
        if now > self.not_after {
            Some(format!(
                "the certificate expired on {}",
                day(&self.not_after)
            ))
        } else if now < self.not_before {
            Some(format!(
                "the certificate is not valid before {}",
                day(&self.not_before)
            ))
        } else {
            None
        }
    }

    /// The TLS configuration with this certificate and its key.
    pub(super) fn server_config(
        &self,
        key: PrivateKeyDer<'static>,
    ) -> Result<Arc<rustls::ServerConfig>, String> {
        // The other provider of rustls builds a C library. This one lacks only
        // the post-quantum key exchange, which is why it is marked deprecated.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| format!("TLS is not available: {error}"))?
            .with_no_client_auth()
            .with_single_cert(self.chain.clone(), key)
            .map_err(|error| match error {
                rustls::Error::InconsistentKeys(_) => {
                    "the private key does not belong to the certificate".to_owned()
                }
                // Never the error's own text: it may quote the input.
                _ => "the certificate and private key cannot be used for TLS".to_owned(),
            })?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        // Nothing of a session is kept for callers that have shown no key.
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(Arc::new(config))
    }
}

fn pem_text(certificate: &[u8]) -> String {
    let mut text = "-----BEGIN CERTIFICATE-----\n".to_owned();
    let base64 = STANDARD.encode(certificate);
    let mut rest = base64.as_str();
    while !rest.is_empty() {
        let (line, more) = rest.split_at(rest.len().min(64));
        text.push_str(line);
        text.push('\n');
        rest = more;
    }
    text.push_str("-----END CERTIFICATE-----\n");
    text
}

fn certified_host(name: &x509_parser::extensions::GeneralName<'_>) -> Option<String> {
    use x509_parser::extensions::GeneralName;
    match name {
        GeneralName::DNSName(name) => Some(name.trim_end_matches('.').to_ascii_lowercase()),
        GeneralName::IPAddress(bytes) => {
            let address = match *bytes {
                [a, b, c, d] => IpAddr::from([*a, *b, *c, *d]),
                bytes => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
            };
            Some(address.to_string())
        }
        _ => None,
    }
}

/// A certificate with its private key, not saved yet.
pub(super) struct NewCertificate {
    pub(super) certificate: Certificate,
    key: PrivateKeyDer<'static>,
}

impl NewCertificate {
    /// Make one for the hosts that clients of `listen` may use.
    pub(super) fn make(listen: &Listen) -> Result<Self, String> {
        let failed = |error: rcgen::Error| format!("a certificate could not be made: {error}");
        let mut params = rcgen::CertificateParams::new(listen.hosts()).map_err(failed)?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Pumas network access");
        let now = chrono::Utc::now();
        let date = |time: chrono::DateTime<chrono::Utc>| {
            use chrono::Datelike;
            rcgen::date_time_ymd(time.year(), time.month() as u8, time.day() as u8)
        };
        params.not_before = date(now - VALID_BEFORE);
        params.not_after = date(now + VALID_FOR);
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        // ECDSA P-256: small enough for every keychain, and known to every
        // client.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(failed)?;
        let made = params.self_signed(&key).map_err(failed)?;
        Ok(Self {
            certificate: Certificate {
                id: random_id(),
                source: CertificateSource::Pumas,
                pem: made.pem(),
            },
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        })
    }

    /// Take one the owner supplies.
    pub(super) fn supplied(pem: &str, key_pem: &Secret) -> Result<Self, String> {
        let checked = CheckedCertificate::read(pem)?;
        if let Some(reason) = checked.not_valid_now() {
            return Err(reason);
        }
        if key_pem.expose().len() > MAX_PEM_BYTES {
            return Err("the private key is too large".into());
        }
        let key = PrivateKeyDer::from_pem_slice(key_pem.expose().as_bytes()).map_err(|_| {
            "the text holds no private key Pumas can read; paste PEM text of a key without a passphrase"
        })?;
        checked.server_config(key.clone_key())?;
        Ok(Self {
            certificate: Certificate {
                id: random_id(),
                source: CertificateSource::Supplied,
                pem: checked.pem,
            },
            key,
        })
    }

    pub(super) fn server_config(&self) -> Result<Arc<rustls::ServerConfig>, String> {
        CheckedCertificate::read(&self.certificate.pem)?.server_config(self.key.clone_key())
    }

    /// Save the private key in the secret store.
    pub(super) async fn store_key(&self, keychain: &Keychain) -> Result<(), String> {
        let value = Secret::new(format!(
            "{}:{}",
            key_form(&self.key).ok_or("the private key is of a form Pumas cannot save")?,
            STANDARD.encode(self.key.secret_der())
        ));
        if cfg!(windows) && value.expose().len() > WINDOWS_MAX_KEY_CHARS {
            return Err("the private key is too large for the Windows Credential Manager; use a certificate with an ECDSA key".into());
        }
        let id = self.certificate.id.clone();
        keychain
            .run(move |secrets| secrets.store(SecretKind::NetworkCertificateKey, &id, &value))
            .await
    }
}

const FORMS: [&str; 3] = ["pkcs8", "pkcs1", "sec1"];

fn key_form(key: &PrivateKeyDer<'_>) -> Option<&'static str> {
    match key {
        PrivateKeyDer::Pkcs8(_) => Some(FORMS[0]),
        PrivateKeyDer::Pkcs1(_) => Some(FORMS[1]),
        PrivateKeyDer::Sec1(_) => Some(FORMS[2]),
        _ => None,
    }
}

fn random_id() -> String {
    // The first half of a fresh key is as random as an id needs to be.
    pumas_library::secret_store::generate_ephemeral_key().expose()[..32].to_owned()
}

/// How long the keychain, which may be showing an unlock prompt, is waited
/// for.
const KEYCHAIN_WAIT: Duration = Duration::from_secs(60);

/// The secret store, waited for until it answers, Pumas quits or
/// [`KEYCHAIN_WAIT`] is over.
#[derive(Clone)]
pub(super) struct Keychain {
    pub(super) secrets: SecretStore,
    pub(super) quitting: ShutdownRequest,
    /// Requested when the owner turns network access off: what is under way
    /// for it stops waiting.
    pub(super) turned_off: Arc<Mutex<ShutdownRequest>>,
}

impl Keychain {
    pub(super) fn turned_off(&self) -> std::sync::MutexGuard<'_, ShutdownRequest> {
        self.turned_off
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Why no private key can be kept here, if none can.
    pub(super) fn unavailable(&self) -> Option<String> {
        match self.secrets.status(SecretKind::NetworkCertificateKey) {
            SecretStoreStatus::Available => None,
            SecretStoreStatus::Unavailable { reason } => Some(reason),
        }
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&SecretStore) -> Result<T, SecretStoreRefusal> + Send + 'static,
    ) -> Result<T, String> {
        let turned_off = self.turned_off().clone();
        tokio::select! {
            answer = self.secrets.blocking(work) => match answer {
                Ok(result) => result.map_err(SecretStoreRefusal::into_reason),
                Err(error) => Err(error.to_string()),
            },
            () = tokio::time::sleep(KEYCHAIN_WAIT) => Err(
                "the OS keychain did not answer in time (it may be waiting to be unlocked)".into(),
            ),
            () = self.quitting.clone().requested() => Err("Pumas is quitting".into()),
            () = turned_off.requested() => Err(super::TURNED_OFF.into()),
        }
    }
}

impl Certificate {
    /// Its TLS configuration, with the private key from the secret store.
    pub(super) async fn server_config(
        &self,
        keychain: &Keychain,
    ) -> Result<Arc<rustls::ServerConfig>, String> {
        let checked = CheckedCertificate::read(&self.pem)?;
        let id = self.id.clone();
        let saved = keychain
            .run(move |secrets| secrets.load(SecretKind::NetworkCertificateKey, &id))
            .await?
        .ok_or("the certificate's private key is no longer in the OS keychain; make a new certificate or supply one again")?;
        let unreadable = || {
            "the certificate's private key in the OS keychain cannot be read; make a new certificate or supply one again".to_owned()
        };
        let (form, der) = saved.expose().split_once(':').ok_or_else(unreadable)?;
        let der = STANDARD.decode(der).map_err(|_| unreadable())?;
        let key = match FORMS.iter().position(|known| *known == form) {
            Some(0) => PrivateKeyDer::Pkcs8(der.into()),
            Some(1) => PrivateKeyDer::Pkcs1(der.into()),
            Some(2) => PrivateKeyDer::Sec1(der.into()),
            _ => return Err(unreadable()),
        };
        checked.server_config(key)
    }

    /// Remove the private key of a certificate no longer used.
    pub(super) async fn forget_key(&self, keychain: &Keychain) {
        let id = self.id.clone();
        let removed = keychain
            .run(move |secrets| secrets.delete(SecretKind::NetworkCertificateKey, &id))
            .await;
        if let Err(reason) = removed {
            tracing::warn!(
                "The key of a certificate no longer used stays in the keychain: {reason}"
            );
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::settings::Encryption;
    use super::*;

    pub(in super::super) fn listen() -> Listen {
        Listen {
            interface: "lo".into(),
            address: "127.0.0.1".parse().unwrap(),
            port: 9400,
            encryption: Encryption::Tls,
            host_names: vec!["desk.local".into(), "10.0.0.7".into()],
        }
    }

    #[test]
    fn a_made_certificate_is_for_every_host_of_the_listener_and_ends() {
        let listen = listen();
        let made = NewCertificate::make(&listen).unwrap();
        let checked = CheckedCertificate::read(&made.certificate.pem).unwrap();
        for host in listen.hosts() {
            assert!(checked.covers(&host), "{host}: {:?}", checked.hosts);
        }
        assert!(!checked.covers("other.local"));
        assert_eq!(checked.not_valid_now(), None);
        assert!(checked.not_after - checked.not_before <= chrono::Duration::days(825));
        assert_eq!(checked.fingerprint.len(), 32 * 3 - 1);
        let curve = x509_parser::oid_registry::OID_EC_P256;
        let (_, parsed) = x509_parser::parse_x509_certificate(&checked.chain[0]).unwrap();
        let algorithm = &parsed.public_key().algorithm;
        assert_eq!(
            algorithm.parameters.as_ref().unwrap().as_oid().unwrap(),
            curve
        );
        assert_ne!(
            made.certificate.pem,
            NewCertificate::make(&listen).unwrap().certificate.pem
        );
    }

    #[tokio::test]
    async fn the_private_key_is_only_in_the_secret_store() {
        let (secrets, memory) = SecretStore::in_memory();
        let keychain = Keychain {
            secrets,
            quitting: ShutdownRequest::default(),
            turned_off: Arc::default(),
        };
        let made = NewCertificate::make(&listen()).unwrap();
        made.store_key(&keychain).await.unwrap();
        let saved = memory
            .get(SecretKind::NetworkCertificateKey, &made.certificate.id)
            .unwrap();
        assert!(saved.len() <= WINDOWS_MAX_KEY_CHARS);
        let document = serde_json::to_string(&made.certificate).unwrap();
        assert!(!document.contains("PRIVATE"));
        assert!(!document.contains(saved.split_once(':').unwrap().1));
        made.certificate.server_config(&keychain).await.unwrap();
        made.certificate.forget_key(&keychain).await;
        let reason = made.certificate.server_config(&keychain).await.unwrap_err();
        assert!(reason.contains("no longer in the OS keychain"), "{reason}");
    }

    #[test]
    fn a_supplied_certificate_is_checked_with_its_key() {
        let make = |change: fn(&mut rcgen::CertificateParams)| {
            let mut params =
                rcgen::CertificateParams::new(vec!["*.example.org".to_owned()]).unwrap();
            change(&mut params);
            let key = rcgen::KeyPair::generate().unwrap();
            (params.self_signed(&key).unwrap().pem(), key.serialize_pem())
        };
        let (certificate, key) = make(|_| {});
        let taken = NewCertificate::supplied(&certificate, &Secret::new(key.clone())).unwrap();
        assert_eq!(taken.certificate.source, CertificateSource::Supplied);
        let checked = CheckedCertificate::read(&certificate).unwrap();
        // Text that also holds the key, as some tools write it: the key goes
        // nowhere but to the keychain.
        for both in [
            format!("{key}{certificate}"),
            format!("note\n{certificate}{key}"),
        ] {
            let taken = NewCertificate::supplied(&both, &Secret::new(both.clone())).unwrap();
            assert_eq!(taken.certificate.pem, checked.pem);
            assert!(!taken.certificate.pem.contains("PRIVATE"));
        }
        assert!(checked.covers("desk.example.org"));
        assert!(!checked.covers("example.org"));
        assert!(!checked.covers("a.b.example.org"));

        let refused = |certificate: &str, key: &str| {
            let reason = NewCertificate::supplied(certificate, &Secret::new(key.to_owned()))
                .err()
                .unwrap();
            assert!(!reason.contains("PRIVATE KEY"), "{reason}");
            reason
        };
        let (other, _) = make(|_| {});
        assert!(refused(&other, &key).contains("does not belong"));
        assert!(refused("text", &key).contains("no certificate"));
        assert!(refused(&certificate, "text").contains("no private key"));
        assert!(refused(&certificate, &certificate).contains("no private key"));
        let (expired, key) = make(|params| params.not_after = rcgen::date_time_ymd(2020, 1, 1));
        assert!(refused(&expired, &key).contains("expired on 2020-01-01"));
    }
}
