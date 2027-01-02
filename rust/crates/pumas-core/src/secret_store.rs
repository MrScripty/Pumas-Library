//! The one secret store of Pumas: the OS keychain.
//!
//! Every secret Pumas keeps between sessions (saved S3 source credentials,
//! the Hugging Face token, the GitHub API token) lives in the OS keychain:
//! Keychain on macOS, Credential Manager on Windows and the Secret Service
//! (GNOME Keyring, KWallet) on Linux, reached through the `keyring` crate.
//! Pumas never writes a secret to its own files. Where no keychain is
//! available, saving is refused with the reason and the alternatives for
//! that kind of secret; there is no plain-text fallback (ADR 0016).
//!
//! Each kind of secret has its own keychain service, `pumas-library.<kind>`.
//! Refusals carry fixed reasons, never the keychain's own messages, so a
//! secret can never reach an error, a log or a result through them.
//!
//! Keychain calls block (D-Bus, Security.framework, Win32); async callers use
//! [`SecretStore::blocking`].

use crate::{PumasError, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

/// A secret value. `Debug` and `Display` never show it, it is not
/// serializable, and its memory is zeroed when dropped.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The secret itself, for the one place that sends or stores it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

/// A kind of secret Pumas saves. Each kind is one keychain service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecretKind {
    /// Access key, secret and session token of one saved S3 source; the
    /// account is the source's ID.
    S3Source,
    /// The Hugging Face access token.
    HuggingFaceToken,
    /// The GitHub API token.
    GitHubToken,
    /// A connector plugin's credential on one network (ADR 0017 section 2),
    /// such as Community Tokens' box token. The account is built by
    /// [`connector_token_account`]. It reaches the connector on a pipe and is
    /// never written to a file, a log, an event or the desktop contract.
    ConnectorToken,
    /// The owner's API key for one remote provider (ADR 0018 section 3); the
    /// account is the provider's plugin id. It is sent only to that
    /// provider's origin.
    ProviderCredential,
    /// An endpoint key the owner made (ADR 0018 section 6), presented by a
    /// client on `/v1`; the account is the key's id. Its value is otherwise
    /// only in the answer that makes or rotates it.
    EndpointKey,
    /// The private key of the certificate that network access to the model
    /// endpoint uses (ADR 0020), as base64 PKCS#8; the account is the
    /// certificate's id.
    NetworkCertificateKey,
}

impl SecretKind {
    /// The keychain service of this kind. `pumas-library.s3-source` is the
    /// name S3 sources were saved under before this module existed; it is
    /// unchanged, so those entries keep working.
    pub const fn service(self) -> &'static str {
        match self {
            Self::S3Source => "pumas-library.s3-source",
            Self::HuggingFaceToken => "pumas-library.huggingface-token",
            Self::GitHubToken => "pumas-library.github-token",
            Self::ConnectorToken => "pumas-library.connector-token",
            Self::ProviderCredential => "pumas-library.provider-credential",
            Self::EndpointKey => "pumas-library.endpoint-key",
            Self::NetworkCertificateKey => "pumas-library.network-certificate-key",
        }
    }

    /// What a user can do instead when this kind cannot be saved.
    const fn alternatives(self) -> &'static str {
        match self {
            Self::S3Source => {
                "use an AWS profile, the default credential chain or credentials for one import instead"
            }
            Self::HuggingFaceToken => {
                "set the HF_TOKEN environment variable or sign in with the Hugging Face CLI (`hf auth login`) instead"
            }
            Self::GitHubToken => "set the PUMAS_GITHUB_TOKEN environment variable instead",
            Self::ConnectorToken => {
                "a connector's credential is kept only in the keychain, so enrol once a keychain is available"
            }
            Self::ProviderCredential => {
                "set the provider's API key environment variable instead, if it has one"
            }
            Self::EndpointKey => {
                "an endpoint key is kept only in the keychain, so make or use one once a keychain is available"
            }
            Self::NetworkCertificateKey => {
                "the private key of the network certificate is kept only in the keychain, so turn on encrypted network access once a keychain is available"
            }
        }
    }
}

/// Why a connector token account could not be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorAccountRefusal(&'static str);

impl ConnectorAccountRefusal {
    pub fn reason(&self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for ConnectorAccountRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ConnectorAccountRefusal {}

/// The keychain account of a [`SecretKind::ConnectorToken`]:
/// `<plugin id>:<gateway origin>:<box>`.
///
/// The plugin id and box are single tokens without `:` or whitespace. The
/// gateway origin is an `http` or `https` origin (scheme, host and an
/// optional port; no user, path, query or fragment), so the account names
/// one enrolment on one network without ambiguity.
pub fn connector_token_account(
    plugin_id: &str,
    gateway_origin: &str,
    box_name: &str,
) -> std::result::Result<String, ConnectorAccountRefusal> {
    let token = |value: &str| {
        !value.is_empty()
            && !value
                .chars()
                .any(|c| c == ':' || c.is_whitespace() || c.is_control())
    };
    if !token(plugin_id) {
        return Err(ConnectorAccountRefusal(
            "the connector's plugin id must be non-empty with no ':' or whitespace",
        ));
    }
    if !token(box_name) {
        return Err(ConnectorAccountRefusal(
            "the box name must be non-empty with no ':' or whitespace",
        ));
    }
    let origin = url::Url::parse(gateway_origin)
        .map_err(|_| ConnectorAccountRefusal("the gateway origin must be an http or https URL"))?;
    let is_origin = matches!(origin.scheme(), "http" | "https")
        && origin.host_str().is_some_and(|host| !host.is_empty())
        && origin.username().is_empty()
        && origin.password().is_none()
        && origin.path() == "/"
        && origin.query().is_none()
        && origin.fragment().is_none()
        && !gateway_origin.trim_end_matches('/').ends_with(':');
    if !is_origin || gateway_origin.chars().any(char::is_whitespace) {
        return Err(ConnectorAccountRefusal(
            "the gateway origin must be a scheme, host and optional port, with no user, path, query or fragment",
        ));
    }
    // The serialized origin has no trailing slash, so the same gateway is
    // always one account.
    let origin = origin.origin().ascii_serialization();
    Ok(format!("{plugin_id}:{origin}:{box_name}"))
}

/// A fresh per-launch key from the OS-seeded CSPRNG: 32 random bytes in hex.
/// It is an ephemeral secret (ADR 0016) and never enters the store.
pub fn generate_ephemeral_key() -> Secret {
    use rand::RngExt;
    Secret::new(hex::encode(rand::rng().random::<[u8; 32]>()))
}

/// Whether secrets of a kind can be saved on this host, with the reason when not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SecretStoreStatus {
    Available,
    Unavailable { reason: String },
}

/// Why the secret store refused a request. The reason is fixed text that
/// names the cause and, when no keychain exists, the alternatives; it never
/// holds a secret or the keychain's own message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretStoreRefusal {
    reason: String,
    no_keychain: bool,
    unreachable: bool,
}

impl SecretStoreRefusal {
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Whether the refusal is because there is no keychain at all, so
    /// nothing can have been saved in it.
    pub fn no_keychain(&self) -> bool {
        self.no_keychain
    }

    /// Whether the keychain could not be reached: an entry saved in another
    /// session may still exist and was not changed.
    pub fn unreachable(&self) -> bool {
        self.unreachable
    }

    pub fn into_reason(self) -> String {
        self.reason
    }
}

impl std::fmt::Display for SecretStoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SecretStoreRefusal {}

/// A backend's failure class; the store turns it into a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    /// No keychain backend on this host at all.
    NoStore,
    /// A keychain backend that could not be reached this session (on Linux,
    /// no Secret Service on this session's bus). An entry saved in another
    /// session may still exist. Product builds report it on Linux only.
    #[cfg_attr(
        not(any(target_os = "linux", test, feature = "isolated-secrets")),
        allow(dead_code)
    )]
    Unreachable,
    /// A test build, which never uses the OS keychain.
    #[cfg_attr(not(any(test, feature = "isolated-secrets")), allow(dead_code))]
    TestBuild,
    /// The keychain is there but refused access, usually because it is locked.
    Locked,
    /// Anything else.
    #[cfg_attr(any(test, feature = "isolated-secrets"), allow(dead_code))]
    Other,
}

impl Failure {
    fn refusal(self, kind: SecretKind) -> SecretStoreRefusal {
        let reason = match self {
            Self::NoStore | Self::Unreachable => format!(
                "no OS keychain is available on this host (on Linux, a Secret Service such as GNOME Keyring or KWallet must be running); {}",
                kind.alternatives()
            ),
            Self::TestBuild => {
                "this is a test build of Pumas, which never saves secrets in or reads them from the OS keychain"
                    .to_string()
            }
            Self::Locked => "the OS keychain refused access (it may be locked)".to_string(),
            Self::Other => "the OS keychain could not complete the request".to_string(),
        };
        SecretStoreRefusal {
            reason,
            no_keychain: matches!(self, Self::NoStore | Self::TestBuild),
            unreachable: matches!(self, Self::Unreachable),
        }
    }
}

trait Backend: Send + Sync {
    fn status(&self) -> std::result::Result<(), Failure>;
    fn load(&self, service: &str, account: &str) -> std::result::Result<Option<Secret>, Failure>;
    fn store(
        &self,
        service: &str,
        account: &str,
        value: &Secret,
    ) -> std::result::Result<(), Failure>;
    /// Removing an absent entry succeeds.
    fn delete(&self, service: &str, account: &str) -> std::result::Result<(), Failure>;
}

/// The OS keychain through the `keyring` crate. Not compiled into test
/// builds.
#[cfg(not(any(test, feature = "isolated-secrets")))]
struct OsKeychain;

#[cfg(not(any(test, feature = "isolated-secrets")))]
impl OsKeychain {
    fn classify(error: &keyring::Error) -> Failure {
        match error {
            // `NoDefaultStore` comes only from `Entry::new` after a failed
            // setup, which `entry` checks first; a target with no backend at
            // all reports `Invalid("platform", ..)` from `store_status`.
            keyring::Error::NoDefaultStore => Failure::NoStore,
            keyring::Error::Invalid(param, _) if param == "platform" => Failure::NoStore,
            // On Linux a platform failure means no Secret Service could be
            // reached; elsewhere it covers any keychain error, including a
            // cancelled or denied prompt.
            #[cfg(target_os = "linux")]
            keyring::Error::PlatformFailure(_) => Failure::Unreachable,
            #[cfg(not(target_os = "linux"))]
            keyring::Error::PlatformFailure(_) => Failure::Other,
            keyring::Error::NoStorageAccess(_) => Failure::Locked,
            // Kept as before the shared store: the value is never formatted.
            keyring::Error::BadEncoding(_) => Failure::Other,
            _ => Failure::Other,
        }
    }

    /// An error from an entry operation, after the store was reached
    /// (`entry` checks the store first). The Secret Service backend reports
    /// a refused or failed operation as a platform failure too; that is not
    /// an unreachable keychain.
    fn classify_operation(error: &keyring::Error) -> Failure {
        match Self::classify(error) {
            Failure::Unreachable => Failure::Other,
            failure => failure,
        }
    }

    fn entry(service: &str, account: &str) -> std::result::Result<keyring::Entry, Failure> {
        Self.status()?;
        keyring::Entry::new(service, account).map_err(|error| Self::classify(&error))
    }
}

#[cfg(not(any(test, feature = "isolated-secrets")))]
impl Backend for OsKeychain {
    fn status(&self) -> std::result::Result<(), Failure> {
        keyring::Entry::store_status()
            .as_ref()
            .map(|_| ())
            .map_err(Self::classify)
    }

    fn load(&self, service: &str, account: &str) -> std::result::Result<Option<Secret>, Failure> {
        match Self::entry(service, account)?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(Self::classify_operation(&error)),
        }
    }

    fn store(
        &self,
        service: &str,
        account: &str,
        value: &Secret,
    ) -> std::result::Result<(), Failure> {
        Self::entry(service, account)?
            .set_password(value.expose())
            .map_err(|error| Self::classify_operation(&error))
    }

    fn delete(&self, service: &str, account: &str) -> std::result::Result<(), Failure> {
        match Self::entry(service, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(Self::classify_operation(&error)),
        }
    }
}

/// The secret store. Cloning shares the same backend.
#[derive(Clone)]
pub struct SecretStore {
    backend: Arc<dyn Backend>,
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretStore")
    }
}

impl SecretStore {
    /// The OS keychain. Not compiled into test builds, so no test can reach
    /// the developer's keychain.
    #[cfg(not(any(test, feature = "isolated-secrets")))]
    pub fn os() -> Self {
        Self {
            backend: Arc::new(OsKeychain),
        }
    }

    /// Whether this is a test build (`cfg(test)` or the `isolated-secrets`
    /// feature), whose stores never reach the OS keychain. Test harnesses
    /// check it before running a backend binary.
    pub const IS_TEST_BUILD: bool = cfg!(any(test, feature = "isolated-secrets"));

    /// The store used when a caller supplies none: the OS keychain in product
    /// builds. Test builds get an empty in-memory store that reports no
    /// keychain, so no test can read or change the developer's keychain;
    /// tests that need a working store supply one.
    pub fn platform_default() -> Self {
        #[cfg(any(test, feature = "isolated-secrets"))]
        {
            let (store, memory) = Self::in_memory();
            memory
                .test_build
                .store(true, std::sync::atomic::Ordering::SeqCst);
            store
        }
        #[cfg(not(any(test, feature = "isolated-secrets")))]
        {
            Self::os()
        }
    }

    /// Whether secrets of `kind` can be saved here, with the reason when not.
    ///
    /// This does not read an entry. On Linux the keychain connection is made
    /// once per process, when the keychain is first used; a Secret Service
    /// started later is found after Pumas restarts. A configured keychain
    /// can still refuse an operation (for example when it is locked).
    pub fn status(&self, kind: SecretKind) -> SecretStoreStatus {
        match self.backend.status() {
            Ok(()) => SecretStoreStatus::Available,
            Err(failure) => SecretStoreStatus::Unavailable {
                reason: failure.refusal(kind).into_reason(),
            },
        }
    }

    /// The secret saved for `account`, if any.
    pub fn load(
        &self,
        kind: SecretKind,
        account: &str,
    ) -> std::result::Result<Option<Secret>, SecretStoreRefusal> {
        self.backend
            .load(kind.service(), account)
            .map_err(|failure| failure.refusal(kind))
    }

    /// Save `value` for `account`, replacing any saved one.
    pub fn store(
        &self,
        kind: SecretKind,
        account: &str,
        value: &Secret,
    ) -> std::result::Result<(), SecretStoreRefusal> {
        self.backend
            .store(kind.service(), account, value)
            .map_err(|failure| failure.refusal(kind))
    }

    /// Remove the secret saved for `account`; removing none succeeds.
    pub fn delete(
        &self,
        kind: SecretKind,
        account: &str,
    ) -> std::result::Result<(), SecretStoreRefusal> {
        self.backend
            .delete(kind.service(), account)
            .map_err(|failure| failure.refusal(kind))
    }

    /// Run keychain work on a thread of its own; see [`off_runtime`].
    pub async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&SecretStore) -> T + Send + 'static,
    ) -> Result<T> {
        let store = self.clone();
        off_runtime(move || work(&store)).await
    }
}

/// Run blocking keychain work on a thread of its own and await its result.
///
/// A keychain call can wait indefinitely on an unlock prompt. On a runtime
/// blocking thread that would hold runtime shutdown (a runtime waits for its
/// blocking tasks when dropped); a thread of its own is simply abandoned when
/// the process exits.
pub(crate) async fn off_runtime<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pumas-keychain".into())
        .spawn(move || {
            // The caller may have stopped waiting; the result is then dropped.
            let _ = sender.send(work());
        })
        .map_err(|error| {
            PumasError::Other(format!(
                "the secret store thread could not start ({})",
                error.kind()
            ))
        })?;
    receiver
        .await
        .map_err(|_| PumasError::Other("the secret store task failed".into()))
}

#[cfg(any(test, feature = "isolated-secrets"))]
pub use memory::MemorySecrets;

#[cfg(any(test, feature = "isolated-secrets"))]
mod memory {
    use super::{Backend, Failure, Secret, SecretKind, SecretStore};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// One keychain operation, for failure injection.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MemoryOperation {
        Load,
        Store,
        Delete,
    }

    /// An in-memory secret store for tests, with controls to make it
    /// unavailable, fail one operation or corrupt what a store writes.
    #[derive(Default)]
    pub struct MemorySecrets {
        entries: Mutex<HashMap<(String, String), String>>,
        unavailable: AtomicBool,
        unreachable: AtomicBool,
        pub(super) test_build: AtomicBool,
        fail_next: Mutex<Option<MemoryOperation>>,
        corrupt_stores: AtomicBool,
        before_next_store: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        before_next_load: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl MemorySecrets {
        /// Report no keychain, as a host without a Secret Service does.
        pub fn set_available(&self, available: bool) {
            self.unavailable.store(!available, Ordering::SeqCst);
        }

        /// Behave as a keychain that is configured but cannot be reached this
        /// session (Linux without a Secret Service on the bus): the status is
        /// available, and every operation fails.
        pub fn set_unreachable(&self, unreachable: bool) {
            self.unreachable.store(unreachable, Ordering::SeqCst);
        }

        fn missing(&self) -> Option<Failure> {
            if self.test_build.load(Ordering::SeqCst) {
                Some(Failure::TestBuild)
            } else if self.unavailable.load(Ordering::SeqCst) {
                Some(Failure::NoStore)
            } else {
                None
            }
        }

        /// Fail the next `operation` once, as a keychain that refuses it would.
        pub fn fail_next(&self, operation: MemoryOperation) {
            *self.fail_next.lock().unwrap() = Some(operation);
        }

        /// Run `hook` when the next store is made, before it is written (as
        /// another process acting while a keychain prompt is open would).
        pub fn before_next_store(&self, hook: impl FnOnce() + Send + 'static) {
            *self.before_next_store.lock().unwrap() = Some(Box::new(hook));
        }

        /// Run `hook` when the next entry is read, before it is, as one that
        /// waits on an unlock prompt would.
        pub fn before_next_load(&self, hook: impl FnOnce() + Send + 'static) {
            *self.before_next_load.lock().unwrap() = Some(Box::new(hook));
        }

        /// Make every store save something other than what it was given.
        pub fn corrupt_stores(&self, corrupt: bool) {
            self.corrupt_stores.store(corrupt, Ordering::SeqCst);
        }

        /// What is saved for `kind` and `account`.
        pub fn get(&self, kind: SecretKind, account: &str) -> Option<String> {
            self.entries
                .lock()
                .unwrap()
                .get(&(kind.service().to_owned(), account.to_owned()))
                .cloned()
        }

        /// Save directly, as an earlier run would have.
        pub fn put(&self, kind: SecretKind, account: &str, value: &str) {
            self.entries.lock().unwrap().insert(
                (kind.service().to_owned(), account.to_owned()),
                value.to_owned(),
            );
        }

        /// Every saved entry as `(service, account)`.
        pub fn services(&self) -> Vec<(String, String)> {
            self.entries.lock().unwrap().keys().cloned().collect()
        }

        fn check(&self, operation: MemoryOperation) -> Result<(), Failure> {
            if let Some(failure) = self.missing() {
                return Err(failure);
            }
            if self.unreachable.load(Ordering::SeqCst) {
                return Err(Failure::Unreachable);
            }
            let mut fail_next = self.fail_next.lock().unwrap();
            if *fail_next == Some(operation) {
                *fail_next = None;
                // A keychain that is there but refuses this one request.
                return Err(Failure::Locked);
            }
            Ok(())
        }
    }

    impl Backend for MemorySecrets {
        fn status(&self) -> Result<(), Failure> {
            if let Some(failure) = self.missing() {
                Err(failure)
            } else {
                Ok(())
            }
        }

        fn load(&self, service: &str, account: &str) -> Result<Option<Secret>, Failure> {
            let hook = self.before_next_load.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            self.check(MemoryOperation::Load)?;
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&(service.to_owned(), account.to_owned()))
                .map(|value| Secret::new(value.as_str())))
        }

        fn store(&self, service: &str, account: &str, value: &Secret) -> Result<(), Failure> {
            self.check(MemoryOperation::Store)?;
            let hook = self.before_next_store.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            let saved = if self.corrupt_stores.load(Ordering::SeqCst) {
                format!("{}-corrupted", value.expose())
            } else {
                value.expose().to_owned()
            };
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), saved);
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
            self.check(MemoryOperation::Delete)?;
            self.entries
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }
    }

    impl SecretStore {
        /// An in-memory store and its controls, for tests.
        pub fn in_memory() -> (SecretStore, Arc<MemorySecrets>) {
            let memory = Arc::new(MemorySecrets::default());
            (
                SecretStore {
                    backend: memory.clone(),
                },
                memory,
            )
        }
    }
}

#[cfg(any(test, feature = "isolated-secrets"))]
pub use memory::MemoryOperation;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_formats_its_value() {
        let secret = Secret::new("hf_very_secret");
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(format!("{secret}"), "<redacted>");
        assert_eq!(secret.expose(), "hf_very_secret");
    }

    #[test]
    fn each_kind_has_its_own_service_and_s3_keeps_its_name() {
        assert_eq!(SecretKind::S3Source.service(), "pumas-library.s3-source");
        assert_eq!(
            SecretKind::HuggingFaceToken.service(),
            "pumas-library.huggingface-token"
        );
        assert_eq!(
            SecretKind::GitHubToken.service(),
            "pumas-library.github-token"
        );
    }

    #[test]
    fn connector_tokens_have_their_own_service_and_one_account_per_enrolment() {
        assert_eq!(
            SecretKind::ConnectorToken.service(),
            "pumas-library.connector-token"
        );
        let account =
            connector_token_account("community-tokens", "https://communitytokens.org/", "box-1")
                .unwrap();
        assert_eq!(
            account,
            "community-tokens:https://communitytokens.org:box-1"
        );
        // Default ports are dropped; other ports are kept.
        assert_eq!(
            connector_token_account("ct", "http://127.0.0.1:8080", "b").unwrap(),
            "ct:http://127.0.0.1:8080:b"
        );
        assert_eq!(
            connector_token_account("ct", "https://example.org:443", "b").unwrap(),
            "ct:https://example.org:b"
        );
        let (store, memory) = SecretStore::in_memory();
        store
            .store(SecretKind::ConnectorToken, &account, &"box-token".into())
            .unwrap();
        assert_eq!(
            store
                .load(SecretKind::ConnectorToken, &account)
                .unwrap()
                .unwrap()
                .expose(),
            "box-token"
        );
        assert_eq!(
            memory.get(SecretKind::ConnectorToken, &account).as_deref(),
            Some("box-token")
        );
        assert!(store
            .load(SecretKind::GitHubToken, &account)
            .unwrap()
            .is_none());
        store.delete(SecretKind::ConnectorToken, &account).unwrap();
        assert!(memory.services().is_empty());
    }

    #[test]
    fn a_provider_credential_has_its_own_service_and_no_plain_text_fallback() {
        assert_eq!(
            SecretKind::ProviderCredential.service(),
            "pumas-library.provider-credential"
        );
        let (store, memory) = SecretStore::in_memory();
        store
            .store(
                SecretKind::ProviderCredential,
                "openrouter",
                &"fixture-key".into(),
            )
            .unwrap();
        assert_eq!(
            memory
                .get(SecretKind::ProviderCredential, "openrouter")
                .as_deref(),
            Some("fixture-key")
        );
        memory.set_available(false);
        let refusal = store
            .store(
                SecretKind::ProviderCredential,
                "openrouter",
                &"other-key".into(),
            )
            .unwrap_err();
        assert!(refusal.reason().contains("environment variable"));
        assert!(!refusal.reason().contains("other-key"));
    }

    #[test]
    fn a_connector_account_refuses_ambiguous_parts_with_a_reason() {
        for (plugin, origin, box_name) in [
            ("", "https://a.org", "b"),
            ("a:b", "https://a.org", "b"),
            ("ct", "https://a.org", ""),
            ("ct", "https://a.org", "b c"),
            ("ct", "https://a.org", "b:c"),
            ("ct", "ftp://a.org", "b"),
            ("ct", "https://user@a.org", "b"),
            ("ct", "https://a.org/path", "b"),
            ("ct", "https://a.org?q=1", "b"),
            ("ct", "https://a.org#f", "b"),
            ("ct", "not a url", "b"),
        ] {
            let refusal = connector_token_account(plugin, origin, box_name).unwrap_err();
            assert!(!refusal.reason().is_empty(), "{plugin} {origin} {box_name}");
        }
    }

    #[test]
    fn a_connector_token_without_a_keychain_is_refused_without_a_plain_text_fallback() {
        let (store, memory) = SecretStore::in_memory();
        memory.set_available(false);
        let refusal = store
            .store(
                SecretKind::ConnectorToken,
                "ct:https://a.org:b",
                &"tok".into(),
            )
            .unwrap_err();
        assert!(refusal
            .reason()
            .contains("enrol once a keychain is available"));
        assert!(!refusal.reason().contains("tok"));
        assert!(memory.services().is_empty());
    }

    #[test]
    fn ephemeral_keys_are_long_random_and_redacted() {
        let a = generate_ephemeral_key();
        let b = generate_ephemeral_key();
        assert_eq!(a.expose().len(), 64);
        assert_ne!(a.expose(), b.expose());
        assert_eq!(format!("{a:?}"), "Secret(<redacted>)");
    }

    #[test]
    fn without_a_keychain_every_operation_is_refused_with_the_kinds_alternatives() {
        let (store, memory) = SecretStore::in_memory();
        memory.set_available(false);
        let refusal = store
            .store(SecretKind::HuggingFaceToken, "default", &"hf_x".into())
            .unwrap_err();
        assert!(refusal.reason().starts_with("no OS keychain is available"));
        assert!(refusal.reason().contains("HF_TOKEN"));
        assert!(!refusal.reason().contains("hf_x"));
        assert_eq!(
            store.status(SecretKind::S3Source),
            SecretStoreStatus::Unavailable {
                reason: "no OS keychain is available on this host (on Linux, a Secret Service such as GNOME Keyring or KWallet must be running); use an AWS profile, the default credential chain or credentials for one import instead".into()
            }
        );
        assert!(store.load(SecretKind::GitHubToken, "default").is_err());
        assert!(store.delete(SecretKind::GitHubToken, "default").is_err());
    }

    #[test]
    fn kinds_are_kept_apart_and_deleting_nothing_succeeds() {
        let (store, memory) = SecretStore::in_memory();
        store
            .store(SecretKind::HuggingFaceToken, "default", &"hf_a".into())
            .unwrap();
        assert!(store
            .load(SecretKind::GitHubToken, "default")
            .unwrap()
            .is_none());
        assert_eq!(
            memory
                .get(SecretKind::HuggingFaceToken, "default")
                .as_deref(),
            Some("hf_a")
        );
        store.delete(SecretKind::GitHubToken, "default").unwrap();
        store
            .delete(SecretKind::HuggingFaceToken, "default")
            .unwrap();
        assert!(memory.services().is_empty());
    }

    #[test]
    fn test_builds_never_default_to_the_os_keychain() {
        let store = SecretStore::platform_default();
        assert!(matches!(
            store.status(SecretKind::HuggingFaceToken),
            SecretStoreStatus::Unavailable { ref reason } if reason.contains("test build")
        ));
        let refusal = store
            .store(SecretKind::HuggingFaceToken, "default", &"hf_x".into())
            .unwrap_err();
        assert!(refusal.no_keychain() && !refusal.unreachable());
    }

    #[test]
    fn an_unreachable_keychain_is_told_apart_from_a_missing_one() {
        let (store, memory) = SecretStore::in_memory();
        memory.set_unreachable(true);
        assert_eq!(
            store.status(SecretKind::GitHubToken),
            SecretStoreStatus::Available
        );
        let refusal = store
            .delete(SecretKind::GitHubToken, "default")
            .unwrap_err();
        assert!(refusal.unreachable() && !refusal.no_keychain());
        assert!(refusal.reason().contains("no OS keychain is available"));
        memory.set_unreachable(false);
        memory.set_available(false);
        let refusal = store
            .delete(SecretKind::GitHubToken, "default")
            .unwrap_err();
        assert!(refusal.no_keychain() && !refusal.unreachable());
    }
}
