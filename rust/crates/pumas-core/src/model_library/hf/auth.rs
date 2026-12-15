//! The Hugging Face access token: where it comes from and where Pumas keeps it.
//!
//! The token is resolved in this order:
//! 1. the token Pumas saved in the OS keychain (the shared secret store,
//!    service `pumas-library.huggingface-token`);
//! 2. the `HF_TOKEN` environment variable;
//! 3. the Hugging Face CLI login (`~/.cache/huggingface/token`).
//!
//! The last two belong to the user and the Hugging Face CLI; Pumas only reads
//! them. Saving a token needs a keychain: without one the save is refused with
//! the reason and those two alternatives, and nothing is written to disk.
//!
//! Pumas 0.8 and earlier saved the token in plain text at
//! `{pumas_config_dir}/hf_token`. When the client starts, that file is moved
//! into the keychain: the token is stored, read back and compared, and only
//! then is the file deleted. If the keychain is unavailable the file stays,
//! is used for the session and is reported with the reason. Pumas never
//! writes the file again. See ADR 0016.

use crate::secret_store::{Secret, SecretKind, SecretStore, SecretStoreRefusal, SecretStoreStatus};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// The plain-text token file of earlier Pumas versions, in the config directory.
#[cfg_attr(all(feature = "isolated-secrets", not(test)), allow(dead_code))]
const LEGACY_TOKEN_FILENAME: &str = "hf_token";

/// HuggingFace environment variable for authentication tokens.
const HF_TOKEN_ENV_VAR: &str = "HF_TOKEN";

/// HuggingFace whoami endpoint for token validation.
pub(crate) const HF_WHOAMI_URL: &str = "https://huggingface.co/api/whoami-v2";

/// The keychain entry of the Hugging Face token.
const KIND: SecretKind = SecretKind::HuggingFaceToken;
const ACCOUNT: &str = "default";

/// Status of HuggingFace authentication.
///
/// Returned by `get_auth_status()` to indicate whether a valid
/// token is configured and which source it was resolved from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HfAuthStatus {
    /// Whether the token was validated successfully against the HF API.
    pub authenticated: bool,
    /// HuggingFace username, if authenticated.
    pub username: Option<String>,
    /// Where the validated token was resolved from: `"pumas_keychain"` (saved
    /// by Pumas in the OS keychain), `"env_var"` (`HF_TOKEN`), `"hf_cache"`
    /// (the Hugging Face CLI login) or `"pumas_config"` (the plain-text file
    /// of an earlier Pumas that could not be moved into the keychain; see
    /// `legacy_token_file`).
    pub token_source: Option<String>,
    /// Whether a token can be saved on this host, with the reason when not.
    /// Absent from owners that predate the shared secret store.
    #[serde(default)]
    pub token_store: Option<SecretStoreStatus>,
    /// A plain-text token file left by an earlier Pumas that is still on
    /// disk, with why it is still there.
    #[serde(default)]
    pub legacy_token_file: Option<HfLegacyTokenFile>,
    /// Whether Pumas keeps a token (in the OS keychain, or in the plain-text
    /// file of an earlier Pumas) that signing out removes, whether or not
    /// Hugging Face accepts it.
    #[serde(default)]
    pub pumas_token_saved: bool,
}

/// A plain-text token file of an earlier Pumas that is still on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HfLegacyTokenFile {
    /// Where the file is.
    pub path: String,
    /// Why it is still there, and what to do about it.
    pub reason: String,
}

/// Where the token in use came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HfTokenSource {
    PumasKeychain,
    /// The legacy plain-text file, used while it cannot be migrated.
    PumasLegacyFile,
    /// The legacy file, kept because its copy in the keychain could not be
    /// verified. Not retried this session; the next start resolves again
    /// (and uses a differing entry, reporting this file).
    PumasLegacyFileUnverified,
    EnvVar,
    HfCliCache,
}

impl HfTokenSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::PumasKeychain => "pumas_keychain",
            Self::PumasLegacyFile | Self::PumasLegacyFileUnverified => "pumas_config",
            Self::EnvVar => "env_var",
            Self::HfCliCache => "hf_cache",
        }
    }
}

/// How the token in use was obtained.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HfTokenProvenance {
    pub(crate) source: Option<HfTokenSource>,
    pub(crate) legacy_token_file: Option<HfLegacyTokenFile>,
    /// Whether a token can be saved here, as last found by reading the
    /// keychain; `None` until the saved token has been resolved.
    pub(crate) token_store: Option<SecretStoreStatus>,
    /// A sign-out removed the plain-text file but the keychain refused the
    /// delete, so a saved entry may remain until a resolution reads it.
    pub(crate) saved_entry_may_remain: bool,
}

impl HfTokenProvenance {
    /// Whether the token in use is one Pumas keeps and signing out removes,
    /// or a saved entry may remain after a refused sign-out.
    pub(crate) fn pumas_token_saved(&self) -> bool {
        self.saved_entry_may_remain
            || matches!(
                self.source,
                Some(
                    HfTokenSource::PumasKeychain
                        | HfTokenSource::PumasLegacyFile
                        | HfTokenSource::PumasLegacyFileUnverified
                )
            )
    }
}

/// Serializes token resolution (and its migration), saving and signing out:
/// within this process, and with other Pumas processes through an advisory
/// lock on an empty lock file next to the legacy token file.
static CHANGES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The lock file, which holds nothing; it only orders Pumas processes.
const LOCK_FILENAME: &str = ".hf_token.lock";

/// Releases the file lock before the process lock (`Drop` runs before the
/// fields drop), so the next holder in this process never waits on it, and
/// unlocks explicitly so a child that inherited the descriptor cannot hold it.
struct ChangeGuard {
    file: Option<std::fs::File>,
    _process: std::sync::MutexGuard<'static, ()>,
}

impl Drop for ChangeGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = fs2::FileExt::unlock(&file);
        }
    }
}

fn changes(c: &HfCredentials) -> ChangeGuard {
    let process = CHANGES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = c.legacy_file.as_deref().and_then(|path| {
        let dir = path.parent().filter(|dir| dir.is_dir())?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(dir.join(LOCK_FILENAME)).ok()?;
        fs2::FileExt::lock_exclusive(&file).ok()?;
        Some(file)
    });
    ChangeGuard {
        file,
        _process: process,
    }
}

/// The token a client starts with and how it was obtained.
#[derive(Debug, Default)]
pub(crate) struct ResolvedHfToken {
    pub(crate) token: Option<Secret>,
    pub(crate) provenance: HfTokenProvenance,
}

/// Where a client finds and keeps its token.
#[derive(Clone, Debug)]
pub(crate) struct HfCredentials {
    store: SecretStore,
    /// The plain-text file of earlier Pumas versions, to migrate.
    legacy_file: Option<PathBuf>,
    /// Read `HF_TOKEN`.
    read_env: bool,
    /// The Hugging Face CLI login file.
    hf_cli_file: Option<PathBuf>,
}

/// Where the Hugging Face CLI keeps its login, as `huggingface_hub` resolves
/// it: `HF_TOKEN_PATH`, else `$HF_HOME/token`, else
/// `$XDG_CACHE_HOME/huggingface/token`, else `~/.cache/huggingface/token`.
#[cfg_attr(any(test, feature = "isolated-secrets"), allow(dead_code))]
fn hf_cli_token_path(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    let expand = |value: std::ffi::OsString| -> Option<PathBuf> {
        let path = PathBuf::from(value);
        match path.strip_prefix("~") {
            Ok(rest) => home.as_ref().map(|home| home.join(rest)),
            Err(_) => Some(path),
        }
    };
    if let Some(path) = set("HF_TOKEN_PATH") {
        return expand(path);
    }
    let hf_home = match set("HF_HOME") {
        Some(value) => expand(value)?,
        None => match set("XDG_CACHE_HOME") {
            Some(value) => expand(value)?.join("huggingface"),
            None => home.as_ref()?.join(".cache").join("huggingface"),
        },
    };
    Some(hf_home.join("token"))
}

/// What the legacy file name holds, relative to the Hugging Face CLI login.
enum LegacyFile<'a> {
    /// No file there, or the place the CLI login keeps its data (the login
    /// links through it, or is the same single file): that is the CLI login,
    /// which Pumas reads but never copies, moves or deletes.
    None,
    /// A link to the CLI login (or the other of its two hard links): not a
    /// Pumas copy. It is removed without copying, so the login is followed
    /// live; removing it leaves the login in place.
    LinkToCliLogin(&'a Path),
    /// A plain-text token file of an earlier Pumas.
    Pumas(&'a Path),
}

fn legacy_file(c: &HfCredentials) -> LegacyFile<'_> {
    let Some(path) = c.legacy_file.as_deref() else {
        return LegacyFile::None;
    };
    let Some(cli) = c.hf_cli_file.as_deref() else {
        return LegacyFile::Pumas(path);
    };
    if links_through(cli, path) {
        return LegacyFile::None;
    }
    if same_file(path, cli) {
        let meta = std::fs::symlink_metadata(path).ok();
        return if unlinking_keeps_cli_login(meta.as_ref(), cli) {
            LegacyFile::LinkToCliLogin(path)
        } else {
            LegacyFile::None
        };
    }
    LegacyFile::Pumas(path)
}

impl HfCredentials {
    /// The user's credentials: `store`, the legacy file, `HF_TOKEN` and the
    /// Hugging Face CLI login.
    ///
    /// Test builds never read or migrate the developer's token files or
    /// environment: they get `isolated(store)`, and tests that exercise the
    /// files name scratch ones.
    pub(crate) fn ambient(store: SecretStore) -> Self {
        #[cfg(any(test, feature = "isolated-secrets"))]
        {
            Self::isolated(store)
        }
        #[cfg(not(any(test, feature = "isolated-secrets")))]
        {
            Self {
                store,
                legacy_file: crate::platform::paths::pumas_config_dir()
                    .ok()
                    .map(|dir| dir.join(LEGACY_TOKEN_FILENAME)),
                read_env: true,
                hf_cli_file: hf_cli_token_path(|name| std::env::var_os(name), dirs::home_dir()),
            }
        }
    }

    /// Only `store`: no legacy file and no ambient token.
    #[cfg(any(test, feature = "isolated-secrets"))]
    pub(crate) fn isolated(store: SecretStore) -> Self {
        Self {
            store,
            legacy_file: None,
            read_env: false,
            hf_cli_file: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_files(
        store: SecretStore,
        legacy_file: PathBuf,
        hf_cli_file: PathBuf,
    ) -> Self {
        Self {
            store,
            legacy_file: Some(legacy_file),
            read_env: false,
            hf_cli_file: Some(hf_cli_file),
        }
    }

    /// Whether a token can be saved here, without reading the keychain.
    pub(crate) fn configured_store_status(&self) -> SecretStoreStatus {
        self.store.status(KIND)
    }

    /// Whether a token can be saved here, given a read of the entry: a
    /// keychain that is configured can still refuse (locked, not reachable).
    fn status_after(&self, read: &Result<Option<Secret>, SecretStoreRefusal>) -> SecretStoreStatus {
        match read {
            Err(refusal) => SecretStoreStatus::Unavailable {
                reason: refusal.reason().to_owned(),
            },
            Ok(_) => self.store.status(KIND),
        }
    }
}

/// Why a token could not be saved or cleared.
#[derive(Debug)]
pub(crate) enum HfTokenChangeError {
    Keychain(String),
    LegacyFile(String),
}

impl HfTokenChangeError {
    pub(crate) fn into_error(self) -> crate::PumasError {
        let (field, message) = match self {
            // Not `hf_…`: the RPC public-text filter takes such a word for a
            // token and would redact the field name.
            Self::Keychain(reason) => ("huggingface_token.keychain", reason),
            Self::LegacyFile(reason) => ("huggingface_token.legacy_file", reason),
        };
        crate::PumasError::Validation {
            field: field.into(),
            message,
        }
    }
}

fn legacy_notice(path: &Path, reason: impl Into<String>) -> HfLegacyTokenFile {
    HfLegacyTokenFile {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

/// A non-empty, trimmed token from a file. A missing file is `None`.
fn read_token_file(path: &Path) -> std::io::Result<Option<Secret>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let text = zeroize::Zeroizing::new(text);
            let token = text.trim();
            Ok((!token.is_empty()).then(|| Secret::new(token)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Remove the legacy file durably. A missing file is already removed. Once
/// the file is unlinked it is gone; a failed directory sync is only logged.
/// A symbolic link (or a file with other hard links) is refused: unlinking
/// it would leave the token in plain text elsewhere while reporting it as
/// moved.
fn remove_legacy_file(path: &Path, cli_file: Option<&Path>) -> std::io::Result<()> {
    // The other name being the Hugging Face CLI login is fine (it is not a
    // Pumas copy), but only when removing this name leaves the login's data
    // in place; Pumas never deletes the login.
    let meta = std::fs::symlink_metadata(path).ok();
    if cli_file.is_some_and(|cli| links_through(cli, path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            CLI_LOGIN_SHARED,
        ));
    }
    let shares_cli_login = cli_file.is_some_and(|cli| same_file(path, cli));
    let is_cli_login = shares_cli_login
        && cli_file.is_some_and(|cli| unlinking_keeps_cli_login(meta.as_ref(), cli));
    if shares_cli_login && !is_cli_login {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            CLI_LOGIN_SHARED,
        ));
    }
    #[cfg(unix)]
    if !is_cli_login {
        use std::os::unix::fs::MetadataExt;
        if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.nlink() > 1) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "the legacy token file has other hard links",
            ));
        }
    }
    // A link whose target is gone holds no token: it is removed like a file.
    if !is_cli_login
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
        && std::fs::metadata(path).is_ok()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the legacy token file is a symbolic link",
        ));
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            warn!(
                "The removal of the plain-text Hugging Face token file could not be synced ({})",
                error.kind()
            );
        }
    }
    Ok(())
}

const CLI_LOGIN_SHARED: &str = "the Hugging Face CLI login is this file";

/// Whether removing the legacy name (`meta`) leaves the CLI login's data in
/// place: the legacy name is a link to it, or one of exactly two hard links
/// whose other name is the login itself.
fn unlinking_keeps_cli_login(meta: Option<&std::fs::Metadata>, cli: &Path) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_file()
            && meta.nlink() == 2
            && std::fs::symlink_metadata(cli).is_ok_and(|cli| cli.is_file())
    }
    #[cfg(not(unix))]
    {
        let _ = cli;
        false
    }
}

/// Whether following the links from `from` passes through the name `name`.
fn links_through(from: &Path, name: &Path) -> bool {
    let normalized = |path: &Path| -> Option<PathBuf> {
        let parent = std::fs::canonicalize(path.parent()?).ok()?;
        Some(parent.join(path.file_name()?))
    };
    let Some(name) = normalized(name) else {
        return false;
    };
    // The same name (HF_TOKEN_PATH set to the legacy file, or reached through
    // a linked directory) is the login itself.
    if normalized(from).as_ref() == Some(&name) {
        return true;
    }
    let mut current = from.to_path_buf();
    for _ in 0..16 {
        let Ok(next) = std::fs::read_link(&current) else {
            return false;
        };
        let next = match current.parent() {
            Some(parent) if next.is_relative() => parent.join(next),
            _ => next,
        };
        if normalized(&next).as_ref() == Some(&name) {
            return true;
        }
        current = next;
    }
    false
}

/// Whether both paths name the same file (following links).
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}

/// Remove a link to the CLI login left at the legacy name (not a Pumas copy).
/// Returns a notice when it could not be removed; it never advises deleting
/// the login.
fn remove_cli_login_link(c: &HfCredentials, path: &Path) -> Option<HfLegacyTokenFile> {
    remove_legacy_file(path, c.hf_cli_file.as_deref())
        .err()
        .map(|error| {
            legacy_notice(
                path,
                format!(
                    "this link to the Hugging Face CLI login, left by an earlier Pumas, could not be removed ({}); delete the link (the CLI login stays)",
                    error.kind()
                ),
            )
        })
}

/// Why the legacy file could not be deleted, for the notice.
fn removal_failure(path: &Path, error: &std::io::Error) -> String {
    // First: the advice for a link (delete both) would delete the login.
    if error.to_string() == CLI_LOGIN_SHARED {
        return "the Hugging Face CLI login is a link to this file, so deleting it would delete that login; Pumas no longer needs this file once the CLI login holds its own copy".into();
    }
    match std::fs::read_link(path) {
        Ok(target) => format!(
            "it is a link to {}, which holds the token in plain text; delete both",
            target.display()
        ),
        Err(_) if error.kind() == std::io::ErrorKind::Unsupported => {
            "another hard link to this file still holds the token in plain text; delete every link to it".into()
        }
        Err(_) => error.kind().to_string(),
    }
}

/// The token Pumas keeps (the keychain entry, or the legacy file while it
/// cannot be migrated), after moving a legacy file into the keychain.
///
/// Every step is safe to interrupt and repeat: the file is deleted only after
/// the keychain holds the same token, so a run killed between the store and
/// the delete finds both equal next time and finishes by deleting the file.
fn pumas_token(
    c: &HfCredentials,
    saved: Result<Option<Secret>, SecretStoreRefusal>,
) -> (Option<(Secret, HfTokenSource)>, Option<HfLegacyTokenFile>) {
    let keychain_token = |saved: &Result<Option<Secret>, _>| match saved {
        Ok(Some(token)) => Some((token.clone(), HfTokenSource::PumasKeychain)),
        _ => None,
    };
    let path = match legacy_file(c) {
        LegacyFile::None => return (keychain_token(&saved), None),
        LegacyFile::LinkToCliLogin(path) => {
            let notice = remove_cli_login_link(c, path);
            return (keychain_token(&saved), notice);
        }
        LegacyFile::Pumas(path) => path,
    };
    let legacy = match read_token_file(path) {
        Ok(Some(token)) => token,
        Ok(None) => return (keychain_token(&saved), None),
        Err(error) => {
            warn!("A Hugging Face token file of an earlier Pumas could not be read");
            return (
                keychain_token(&saved),
                Some(legacy_notice(
                    path,
                    format!(
                        "this plain-text token file of an earlier Pumas could not be read ({}); delete it",
                        error.kind()
                    ),
                )),
            );
        }
    };
    match saved {
        Ok(Some(saved)) if saved.expose() == legacy.expose() => {
            // Migrated before; the file outlived it (an interrupted run or a
            // failed delete). Finish the migration.
            let notice = remove_legacy_file(path, c.hf_cli_file.as_deref()).err().map(|error| {
                legacy_notice(
                    path,
                    format!(
                        "the token is in the OS keychain, but this plain-text copy could not be deleted ({}); delete it",
                        removal_failure(path, &error)
                    ),
                )
            });
            (Some((saved, HfTokenSource::PumasKeychain)), notice)
        }
        Ok(Some(saved)) => {
            // A different token is saved in the keychain: usually saved by
            // this Pumas after the file was written (after a downgrade the
            // file can be the newer one). The keychain entry is the token in
            // use; the file is not destroyed but reported, for the user.
            (
                Some((saved, HfTokenSource::PumasKeychain)),
                Some(legacy_notice(
                    path,
                    "a different token is saved in the OS keychain and is used; this plain-text file of an earlier Pumas was left in place: delete it, or sign out to remove both (if this file is a link, delete it and its target first)",
                )),
            )
        }
        Ok(None) => migrate(c, path, legacy),
        Err(refusal) => (
            Some((legacy, HfTokenSource::PumasLegacyFile)),
            Some(legacy_notice(
                path,
                format!(
                    "this plain-text token could not be moved into the OS keychain, so it is still used from this file: {}",
                    refusal.reason()
                ),
            )),
        ),
    }
}

/// Store the legacy token in the keychain, read it back, and delete the file
/// only when the copy is verified.
fn migrate(
    c: &HfCredentials,
    path: &Path,
    legacy: Secret,
) -> (Option<(Secret, HfTokenSource)>, Option<HfLegacyTokenFile>) {
    let kept = |reason: String| {
        (
            Some((legacy.clone(), HfTokenSource::PumasLegacyFile)),
            Some(legacy_notice(path, reason)),
        )
    };
    // Another process may have migrated the file or saved a new token since
    // it was read; never overwrite that.
    if !path.exists() {
        let saved = c.store.load(KIND, ACCOUNT).ok().flatten();
        return (
            saved.map(|token| (token, HfTokenSource::PumasKeychain)),
            None,
        );
    }
    if let Err(refusal) = c.store.store(KIND, ACCOUNT, &legacy) {
        warn!("The plain-text Hugging Face token could not be moved into the OS keychain");
        return kept(format!(
            "this plain-text token could not be moved into the OS keychain, so it is still used from this file: {}",
            refusal.reason()
        ));
    }
    match c.store.load(KIND, ACCOUNT) {
        Ok(Some(copy)) if copy.expose() == legacy.expose() => {}
        read => {
            // Never deleted: the lock file is per config directory and best
            // effort, so a differing entry may be a token another Pumas
            // process saved meanwhile.
            warn!("The Hugging Face token copied into the OS keychain could not be verified");
            let reason = if matches!(read, Ok(Some(_))) {
                "the OS keychain held a different token right after this one was copied there (another Pumas may have saved one), so this file is still used for now; the next start uses the keychain entry and leaves this file for you to delete"
            } else {
                "the token was copied into the OS keychain but could not be read back, so it is still used from this file; a later start finishes the move once the copy reads back"
            };
            return (
                Some((legacy.clone(), HfTokenSource::PumasLegacyFileUnverified)),
                Some(legacy_notice(path, reason)),
            );
        }
    }
    // An earlier Pumas (which takes no lock) may have saved a new token here
    // while this one was copied (a keychain prompt can take a while): delete
    // only the token that was copied.
    let replaced = match read_token_file(path) {
        Ok(Some(now)) => now.expose() != legacy.expose(),
        Ok(None) => false,
        Err(_) => true,
    };
    if replaced {
        warn!("The plain-text Hugging Face token file changed while it was moved into the OS keychain");
        return (
            Some((legacy, HfTokenSource::PumasKeychain)),
            Some(legacy_notice(
                path,
                "this plain-text file changed while its token was moved into the OS keychain (an earlier Pumas may have saved a new token), so it was left in place; the token in the keychain is used: delete this file, or sign out to remove both",
            )),
        );
    }
    match remove_legacy_file(path, c.hf_cli_file.as_deref()) {
        Ok(()) => {
            info!("Moved the Hugging Face token from a plain-text file into the OS keychain");
            (Some((legacy, HfTokenSource::PumasKeychain)), None)
        }
        Err(error) => (
            Some((legacy, HfTokenSource::PumasKeychain)),
            Some(legacy_notice(
                path,
                format!(
                    "the token was moved into the OS keychain, but this plain-text copy could not be deleted ({}); delete it",
                    removal_failure(path, &error)
                ),
            )),
        ),
    }
}

/// `HF_TOKEN`, then the Hugging Face CLI login.
fn external_token(c: &HfCredentials) -> Option<(Secret, HfTokenSource)> {
    if c.read_env {
        if let Ok(value) = std::env::var(HF_TOKEN_ENV_VAR) {
            let value = zeroize::Zeroizing::new(value);
            let token = value.trim();
            if !token.is_empty() {
                return Some((Secret::new(token), HfTokenSource::EnvVar));
            }
        }
    }
    let path = c.hf_cli_file.as_deref()?;
    match read_token_file(path) {
        Ok(token) => token.map(|token| (token, HfTokenSource::HfCliCache)),
        Err(_) => {
            warn!("The Hugging Face CLI token file could not be read");
            None
        }
    }
}

fn resolved(
    token: Option<(Secret, HfTokenSource)>,
    legacy_token_file: Option<HfLegacyTokenFile>,
) -> ResolvedHfToken {
    let (token, source) = match token {
        Some((token, source)) => (Some(token), Some(source)),
        None => (None, None),
    };
    ResolvedHfToken {
        token,
        provenance: HfTokenProvenance {
            source,
            legacy_token_file,
            token_store: None,
            saved_entry_may_remain: false,
        },
    }
}

/// Resolve the token, moving a legacy plain-text file into the keychain
/// first. Blocking: run on a blocking thread.
pub(crate) fn resolve(c: &HfCredentials) -> ResolvedHfToken {
    let _changes = changes(c);
    if let Some(path) = c.legacy_file.as_deref() {
        remove_legacy_staging(path);
    }
    // One read of the entry serves both the token and whether one can be
    // saved, so a locked keychain prompts once per resolution.
    let saved = c.store.load(KIND, ACCOUNT);
    let token_store = c.status_after(&saved);
    let (pumas, legacy_token_file) = pumas_token(c, saved);
    let token = pumas.or_else(|| external_token(c));
    if let Some((_, source)) = &token {
        info!("HuggingFace auth token found from {}", source.label());
    }
    let mut resolved = resolved(token, legacy_token_file);
    resolved.provenance.token_store = Some(token_store);
    resolved
}

/// The token to start with before the keychain has been read: the legacy
/// file of an earlier Pumas, `HF_TOKEN` or the Hugging Face CLI login. Reading
/// the keychain can wait on an unlock prompt, so startup does not; `resolve`
/// runs afterwards and replaces this. Test builds resolve in place instead.
#[cfg_attr(any(test, feature = "isolated-secrets"), allow(dead_code))]
pub(crate) fn resolve_without_keychain(c: &HfCredentials) -> ResolvedHfToken {
    let pumas_file = match legacy_file(c) {
        LegacyFile::Pumas(path) => Some(path),
        LegacyFile::None | LegacyFile::LinkToCliLogin(_) => None,
    };
    let legacy = pumas_file.and_then(|path| {
        read_token_file(path).ok().flatten().map(|token| {
            (
                (token, HfTokenSource::PumasLegacyFile),
                legacy_notice(
                    path,
                    "this plain-text token file of an earlier Pumas is in use until the OS keychain has been read; it is then moved into the keychain",
                ),
            )
        })
    });
    match legacy {
        Some((token, notice)) => resolved(Some(token), Some(notice)),
        None => resolved(external_token(c), None),
    }
}

/// Earlier versions staged the token in `.hf_token.*.tmp` next to the file
/// before renaming it into place; a save that was killed left that
/// plain-text copy behind. Delete such leftovers (best effort).
/// How old a staging file of an earlier Pumas must be to count as abandoned.
const STAGING_ABANDONED_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn remove_legacy_staging(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!(".{}.", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        let is_staging = file_name.starts_with(&prefix) && file_name.ends_with(".tmp");
        // A recent one may be an older Pumas's save in progress (it takes no
        // lock); leave it to a later resolution.
        let abandoned = entry
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_file)
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= STAGING_ABANDONED_AFTER);
        if is_staging && abandoned {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => info!("Removed a plain-text Hugging Face token staging file of an earlier Pumas"),
                Err(error) => warn!(
                    "A plain-text Hugging Face token staging file of an earlier Pumas could not be removed ({})",
                    error.kind()
                ),
            }
        }
    }
}

/// Save `token` in the keychain; the legacy file, superseded, is deleted.
/// Blocking. Returns the legacy file still on disk, if its delete failed.
pub(crate) fn save(
    c: &HfCredentials,
    token: &Secret,
) -> Result<Option<HfLegacyTokenFile>, HfTokenChangeError> {
    let _changes = changes(c);
    c.store
        .store(KIND, ACCOUNT, token)
        .map_err(|refusal| HfTokenChangeError::Keychain(refusal.into_reason()))?;
    let path = match legacy_file(c) {
        LegacyFile::None => return Ok(None),
        LegacyFile::LinkToCliLogin(path) => return Ok(remove_cli_login_link(c, path)),
        LegacyFile::Pumas(path) => path,
    };
    Ok(remove_legacy_file(path, c.hf_cli_file.as_deref())
        .err()
        .map(|error| {
            legacy_notice(
                path,
                format!(
                    "the new token is in the OS keychain, but this plain-text file of an earlier Pumas could not be deleted ({}); delete it",
                    removal_failure(path, &error)
                ),
            )
        }))
}

/// Signing out failed part way.
#[derive(Debug)]
pub(crate) struct ClearFailure {
    pub(crate) error: HfTokenChangeError,
    /// Set when the plain-text file is already gone and only the keychain
    /// refused: the token that remains without that file.
    pub(crate) without_file: Option<Box<ResolvedHfToken>>,
}

/// Remove every token Pumas keeps: the legacy file first, then the keychain
/// entry, so an interruption never leaves a file that would be migrated back.
/// Blocking. Returns the token still available from `HF_TOKEN` or the
/// Hugging Face CLI, which Pumas does not own.
pub(crate) fn clear(c: &HfCredentials) -> Result<ResolvedHfToken, ClearFailure> {
    let _changes = changes(c);
    if let Some(path) = c.legacy_file.as_deref() {
        remove_legacy_staging(path);
    }
    // A link to the CLI login holds no Pumas token and is never migrated
    // back: one that cannot be removed is reported, and signing out goes on.
    let mut cli_link = None;
    match legacy_file(c) {
        LegacyFile::None => {}
        LegacyFile::LinkToCliLogin(path) => cli_link = remove_cli_login_link(c, path),
        LegacyFile::Pumas(path) => remove_legacy_file(path, c.hf_cli_file.as_deref()).map_err(|error| ClearFailure {
            error: HfTokenChangeError::LegacyFile(if error.to_string() == CLI_LOGIN_SHARED {
                format!(
                    "the plain-text token file of an earlier Pumas could not be deleted ({})",
                    removal_failure(path, &error)
                )
            } else {
                format!(
                    "the plain-text token file of an earlier Pumas could not be deleted ({}); delete {}",
                    removal_failure(path, &error),
                    path.display()
                )
            }),
            without_file: None,
        })?,
    }
    let mut remaining = resolved(external_token(c), cli_link);
    match c.store.delete(KIND, ACCOUNT) {
        Ok(()) => {
            // The keychain was reached: a token can be saved here.
            remaining.provenance.token_store = Some(SecretStoreStatus::Available);
            Ok(remaining)
        }
        // Without a keychain nothing can have been saved in it: signing out
        // is done once the file is gone.
        Err(refusal) if refusal.no_keychain() => Ok(remaining),
        // Never report a sign-out that may have left a saved token behind.
        Err(refusal) if refusal.unreachable() => Err(ClearFailure {
            error: HfTokenChangeError::Keychain(
                "the OS keychain could not be reached in this Pumas session (on Linux, no Secret Service could be reached on the session bus), so a token saved there earlier was not removed and may be used again; once the keychain is running, restart Pumas and sign out again"
                    .into(),
            ),
            without_file: Some(Box::new(remaining)),
        }),
        Err(refusal) => Err(ClearFailure {
            error: HfTokenChangeError::Keychain(refusal.into_reason()),
            without_file: Some(Box::new(remaining)),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_store::{MemoryOperation, MemorySecrets};
    use std::sync::Arc;
    use tempfile::TempDir;

    struct Fixture {
        _dir: TempDir,
        legacy: PathBuf,
        hf_cli: PathBuf,
        memory: Arc<MemorySecrets>,
        credentials: HfCredentials,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let legacy = dir.path().join("config").join(LEGACY_TOKEN_FILENAME);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let hf_cli = dir.path().join("hf-cli-token");
        let (store, memory) = SecretStore::in_memory();
        let credentials = HfCredentials::with_files(store, legacy.clone(), hf_cli.clone());
        Fixture {
            _dir: dir,
            legacy,
            hf_cli,
            memory,
            credentials,
        }
    }

    fn token(resolved: &ResolvedHfToken) -> Option<&str> {
        resolved.token.as_ref().map(Secret::expose)
    }

    #[test]
    fn a_legacy_file_moves_into_the_keychain_and_is_deleted() {
        let f = fixture();
        std::fs::write(&f.legacy, "  hf_legacy\n").unwrap();

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(
            resolved.provenance,
            HfTokenProvenance {
                source: Some(HfTokenSource::PumasKeychain),
                legacy_token_file: None,
                token_store: Some(SecretStoreStatus::Available),
                saved_entry_may_remain: false,
            }
        );
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_legacy"));
        assert!(!f.legacy.exists());

        // Idempotent: the next start finds the keychain entry and no file.
        let again = resolve(&f.credentials);
        assert_eq!(token(&again), Some("hf_legacy"));
        assert_eq!(again.provenance.source, Some(HfTokenSource::PumasKeychain));
        assert!(again.provenance.legacy_token_file.is_none());
    }

    #[test]
    fn staging_copies_left_by_an_earlier_save_are_removed() {
        let f = fixture();
        let dir = f.legacy.parent().unwrap();
        let staged = dir.join(".hf_token.a1B2c3.tmp");
        let in_progress = dir.join(".hf_token.d4E5f6.tmp");
        let unrelated = dir.join(".other.a1B2c3.tmp");
        let old = std::time::SystemTime::now() - 2 * STAGING_ABANDONED_AFTER;
        for (path, modified) in [(&staged, old), (&unrelated, old)] {
            std::fs::write(path, "hf_staged").unwrap();
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        // An earlier Pumas may be about to rename this one into place.
        std::fs::write(&in_progress, "hf_staged").unwrap();

        resolve(&f.credentials);

        assert!(!staged.exists());
        assert!(in_progress.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn without_a_keychain_the_legacy_file_is_kept_used_and_reported() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        f.memory.set_available(false);

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasLegacyFile)
        );
        let notice = resolved.provenance.legacy_token_file.unwrap();
        assert_eq!(notice.path, f.legacy.display().to_string());
        assert!(notice.reason.contains("no OS keychain is available"));
        assert!(notice.reason.contains("HF_TOKEN"));
        assert!(!notice.reason.contains("hf_legacy"));
        assert_eq!(std::fs::read_to_string(&f.legacy).unwrap(), "hf_legacy");
        assert!(f.memory.services().is_empty());

        // When a keychain appears, the next start migrates.
        f.memory.set_available(true);
        let resolved = resolve(&f.credentials);
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasKeychain)
        );
        assert!(!f.legacy.exists());
    }

    #[test]
    fn a_store_that_fails_keeps_the_file() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        f.memory.fail_next(MemoryOperation::Store);

        let resolved = resolve(&f.credentials);

        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasLegacyFile)
        );
        assert!(f.legacy.exists());
        assert!(f.memory.get(KIND, ACCOUNT).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_legacy_link_to_the_cli_login_is_removed_and_the_login_kept() {
        let f = fixture();
        let cli = f.credentials.hf_cli_file.clone().unwrap();
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, "hf_cli").unwrap();
        std::os::unix::fs::symlink(&cli, &f.legacy).unwrap();

        let resolved = resolve(&f.credentials);

        // Removed without a copy: the CLI login is followed live.
        assert_eq!(token(&resolved), Some("hf_cli"));
        assert_eq!(resolved.provenance.source, Some(HfTokenSource::HfCliCache));
        assert_eq!(f.memory.get(KIND, ACCOUNT), None);
        assert!(resolved.provenance.legacy_token_file.is_none());
        assert!(std::fs::symlink_metadata(&f.legacy).is_err());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_cli");
        std::fs::write(&cli, "hf_cli_new").unwrap();
        assert_eq!(token(&resolve(&f.credentials)), Some("hf_cli_new"));
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_login_linking_to_the_legacy_file_is_never_deleted() {
        let f = fixture();
        let cli = f.credentials.hf_cli_file.clone().unwrap();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        std::os::unix::fs::symlink(&f.legacy, &cli).unwrap();

        let resolved = resolve(&f.credentials);

        // It is the CLI login's data: read as the CLI login, never copied,
        // deleted or reported for deletion.
        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(resolved.provenance.source, Some(HfTokenSource::HfCliCache));
        assert_eq!(f.memory.get(KIND, ACCOUNT), None);
        assert!(resolved.provenance.legacy_token_file.is_none());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_legacy");
        // Signing out removes what Pumas keeps; the CLI login stays in use.
        let remaining = clear(&f.credentials).expect("signed out");
        assert_eq!(token(&remaining), Some("hf_legacy"));
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_legacy");
        // Nor does saving a token delete it or advise deleting it.
        assert!(save(&f.credentials, &Secret::new("hf_new"))
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_legacy");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_login_linking_to_a_linked_legacy_file_is_never_broken() {
        let f = fixture();
        let cli = f.credentials.hf_cli_file.clone().unwrap();
        let target = f.legacy.with_file_name("elsewhere");
        std::fs::write(&target, "hf_legacy").unwrap();
        std::os::unix::fs::symlink(&target, &f.legacy).unwrap();
        std::os::unix::fs::symlink(&f.legacy, &cli).unwrap();

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(resolved.provenance.source, Some(HfTokenSource::HfCliCache));
        assert!(resolved.provenance.legacy_token_file.is_none());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_legacy");
        // A different token saved later: the file is still not reported.
        f.memory.put(KIND, ACCOUNT, "hf_saved");
        let again = resolve(&f.credentials);
        assert_eq!(token(&again), Some("hf_saved"));
        assert!(again.provenance.legacy_token_file.is_none());
        clear(&f.credentials).expect("signed out");
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_legacy");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_login_named_at_the_legacy_path_is_never_deleted() {
        // HF_TOKEN_PATH pointing at the legacy file: as a link, and as one of
        // two hard links.
        for hard_link in [false, true] {
            let f = fixture();
            let other = f.legacy.with_file_name("dotfiles-token");
            std::fs::write(&other, "hf_login").unwrap();
            if hard_link {
                std::fs::hard_link(&other, &f.legacy).unwrap();
            } else {
                std::os::unix::fs::symlink(&other, &f.legacy).unwrap();
            }
            let (store, memory) = SecretStore::in_memory();
            let c = HfCredentials::with_files(store, f.legacy.clone(), f.legacy.clone());

            let resolved = resolve(&c);

            assert_eq!(token(&resolved), Some("hf_login"));
            assert_eq!(resolved.provenance.source, Some(HfTokenSource::HfCliCache));
            assert!(resolved.provenance.legacy_token_file.is_none());
            assert_eq!(memory.get(KIND, ACCOUNT), None);
            assert!(save(&c, &Secret::new("hf_new")).unwrap().is_none());
            clear(&c).expect("signed out");
            assert_eq!(std::fs::read_to_string(&f.legacy).unwrap(), "hf_login");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_cli_login_that_cannot_be_removed_does_not_block_sign_out() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let cli = f.credentials.hf_cli_file.clone().unwrap();
        std::fs::write(&cli, "hf_cli").unwrap();
        std::os::unix::fs::symlink(&cli, &f.legacy).unwrap();
        f.memory.put(KIND, ACCOUNT, "hf_saved");
        let dir = f.legacy.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        if std::fs::remove_file(&f.legacy).is_ok() {
            // Running as root: permissions do not stop the unlink.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }

        let remaining = clear(&f.credentials);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let remaining = remaining.expect("signed out");
        assert_eq!(f.memory.get(KIND, ACCOUNT), None);
        let reason = remaining.provenance.legacy_token_file.unwrap().reason;
        assert!(reason.contains("the CLI login stays"), "{reason}");
        assert!(!reason.contains("delete both"), "{reason}");
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "hf_cli");
    }

    #[test]
    fn a_token_saved_by_an_earlier_pumas_during_the_move_is_kept() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_old").unwrap();
        let legacy = f.legacy.clone();
        f.memory
            .before_next_store(move || std::fs::write(&legacy, "hf_newer").unwrap());

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_old"));
        assert_eq!(std::fs::read_to_string(&f.legacy).unwrap(), "hf_newer");
        assert!(resolved
            .provenance
            .legacy_token_file
            .unwrap()
            .reason
            .contains("changed while its token was moved"));
    }

    #[test]
    fn the_cli_login_is_found_where_huggingface_hub_keeps_it() {
        let home = Some(PathBuf::from("/home/u"));
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let path = |pairs, home: &Option<PathBuf>| hf_cli_token_path(env(pairs), home.clone());
        assert_eq!(
            path(&[], &home),
            Some("/home/u/.cache/huggingface/token".into())
        );
        assert_eq!(
            path(&[("XDG_CACHE_HOME", "/c"), ("HF_HOME", "")], &home),
            Some("/c/huggingface/token".into())
        );
        assert_eq!(
            path(&[("XDG_CACHE_HOME", "/c"), ("HF_HOME", "~/hf")], &home),
            Some("/home/u/hf/token".into())
        );
        assert_eq!(
            path(&[("HF_HOME", "/hf"), ("HF_TOKEN_PATH", "/t/token")], &home),
            Some("/t/token".into())
        );
        assert_eq!(path(&[], &None), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_legacy_file_is_moved_but_the_other_link_is_reported() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        let other = f.legacy.with_file_name("other-link");
        std::fs::hard_link(&f.legacy, &other).unwrap();

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasKeychain)
        );
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_legacy"));
        assert!(f.legacy.exists() && other.exists());
        assert!(resolved
            .provenance
            .legacy_token_file
            .unwrap()
            .reason
            .contains("another hard link"));
    }

    #[test]
    fn a_copy_that_reads_back_different_is_kept_with_the_file() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        f.memory.corrupt_stores(true);

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasLegacyFileUnverified)
        );
        assert_eq!(resolved.provenance.source.unwrap().label(), "pumas_config");
        assert!(resolved.provenance.pumas_token_saved());
        assert!(resolved
            .provenance
            .legacy_token_file
            .unwrap()
            .reason
            .contains("held a different token"));
        assert!(f.legacy.exists());
        // It may be another process's token: never deleted. The next start
        // uses it and still reports the file, which is never deleted either.
        let entry = f.memory.get(KIND, ACCOUNT).expect("entry kept");
        assert_ne!(entry, "hf_legacy");
        f.memory.corrupt_stores(false);
        let again = resolve(&f.credentials);
        assert_eq!(token(&again), Some(entry.as_str()));
        assert_eq!(again.provenance.source, Some(HfTokenSource::PumasKeychain));
        assert!(again
            .provenance
            .legacy_token_file
            .unwrap()
            .reason
            .contains("different token is saved"));
        assert!(f.legacy.exists());
    }

    #[test]
    fn a_file_migrated_or_replaced_meanwhile_is_not_stored_again() {
        let f = fixture();
        // Another process saved a new token and removed the file after this
        // one read it.
        f.memory.put(KIND, ACCOUNT, "hf_new");
        let (token, notice) = migrate(&f.credentials, &f.legacy, Secret::new("hf_old"));
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_new"));
        assert_eq!(
            token.map(|(t, _)| t.expose().to_owned()).as_deref(),
            Some("hf_new")
        );
        assert!(notice.is_none());
    }

    #[test]
    fn a_run_interrupted_between_store_and_delete_is_finished_next_time() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        // What a run killed after the verified store, before the delete, leaves.
        f.memory.put(KIND, ACCOUNT, "hf_legacy");

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_legacy"));
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasKeychain)
        );
        assert!(resolved.provenance.legacy_token_file.is_none());
        assert!(!f.legacy.exists());
    }

    #[test]
    fn a_different_keychain_token_wins_and_the_file_is_left_and_reported() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_old").unwrap();
        f.memory.put(KIND, ACCOUNT, "hf_new");

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_new"));
        assert_eq!(
            resolved.provenance.source,
            Some(HfTokenSource::PumasKeychain)
        );
        assert!(resolved.provenance.legacy_token_file.is_some());
        assert_eq!(std::fs::read_to_string(&f.legacy).unwrap(), "hf_old");
    }

    #[test]
    fn the_keychain_comes_before_hf_token_and_the_hf_cli_login() {
        let f = fixture();
        std::fs::write(&f.hf_cli, "hf_cli\n").unwrap();
        let resolved = resolve(&f.credentials);
        assert_eq!(token(&resolved), Some("hf_cli"));
        assert_eq!(resolved.provenance.source, Some(HfTokenSource::HfCliCache));

        f.memory.put(KIND, ACCOUNT, "hf_saved");
        let resolved = resolve(&f.credentials);
        assert_eq!(token(&resolved), Some("hf_saved"));
        // The external file is read, never changed.
        assert_eq!(std::fs::read_to_string(&f.hf_cli).unwrap(), "hf_cli\n");
    }

    #[test]
    fn saving_needs_a_keychain_and_never_writes_a_file() {
        let f = fixture();
        f.memory.set_available(false);
        let refused = save(&f.credentials, &"hf_new".into()).unwrap_err();
        let HfTokenChangeError::Keychain(reason) = refused else {
            panic!("expected a keychain refusal");
        };
        assert!(reason.starts_with("no OS keychain is available"));
        assert!(reason.contains("HF_TOKEN"));
        assert!(reason.contains("hf auth login"));
        assert!(!f.legacy.exists());
        // Only the empty lock file that orders Pumas processes.
        let written: Vec<_> = std::fs::read_dir(f.legacy.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(written, [std::ffi::OsString::from(LOCK_FILENAME)]);
        let lock = f.legacy.parent().unwrap().join(LOCK_FILENAME);
        assert_eq!(std::fs::metadata(lock).unwrap().len(), 0);
    }

    #[test]
    fn saving_replaces_the_legacy_file_and_clearing_removes_both() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_old").unwrap();
        assert_eq!(save(&f.credentials, &"hf_new".into()).unwrap(), None);
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_new"));
        assert!(!f.legacy.exists());

        std::fs::write(&f.legacy, "hf_old").unwrap();
        std::fs::write(&f.hf_cli, "hf_cli").unwrap();
        let remaining = clear(&f.credentials).unwrap();
        assert!(f.memory.get(KIND, ACCOUNT).is_none());
        assert!(!f.legacy.exists());
        // What Pumas does not own stays, and is what remains in use.
        assert_eq!(token(&remaining), Some("hf_cli"));
        assert_eq!(remaining.provenance.source, Some(HfTokenSource::HfCliCache));
    }

    #[test]
    fn signing_out_without_a_keychain_removes_the_file_and_stops_using_it() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_old").unwrap();
        f.memory.set_available(false);
        let remaining = clear(&f.credentials).expect("nothing to remove from a missing keychain");
        assert!(!f.legacy.exists());
        assert!(remaining.token.is_none());
        assert_eq!(remaining.provenance.source, None);
        assert!(remaining.provenance.legacy_token_file.is_none());
    }

    #[test]
    fn signing_out_with_an_unreachable_keychain_says_a_saved_token_may_remain() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_old").unwrap();
        f.memory.set_unreachable(true);
        let Err(failure) = clear(&f.credentials) else {
            panic!("an unreachable keychain cannot confirm the sign-out");
        };
        assert!(!f.legacy.exists());
        let HfTokenChangeError::Keychain(reason) = &failure.error else {
            panic!("keychain refusal expected");
        };
        assert!(
            reason.contains("restart Pumas and sign out again"),
            "{reason}"
        );
        assert!(failure
            .without_file
            .is_some_and(|rest| rest.token.is_none()));
    }

    #[test]
    fn signing_out_is_refused_when_the_keychain_refuses_to_delete() {
        let f = fixture();
        f.memory.put(KIND, ACCOUNT, "hf_saved");
        f.memory.fail_next(MemoryOperation::Delete);
        assert!(matches!(
            clear(&f.credentials),
            Err(ClearFailure {
                error: HfTokenChangeError::Keychain(_),
                without_file: Some(_),
            })
        ));
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_saved"));
    }

    #[test]
    fn test_hf_auth_status_serializes() {
        let status = HfAuthStatus {
            authenticated: true,
            username: Some("testuser".to_string()),
            token_source: Some("pumas_keychain".to_string()),
            token_store: Some(SecretStoreStatus::Available),
            legacy_token_file: None,
            pumas_token_saved: true,
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["authenticated"], true);
        assert_eq!(json["username"], "testuser");
        assert_eq!(json["token_source"], "pumas_keychain");
        assert_eq!(json["token_store"]["status"], "available");
        assert!(json["legacy_token_file"].is_null());
    }

    #[test]
    fn a_status_from_an_older_owner_still_reads() {
        let status: HfAuthStatus = serde_json::from_value(serde_json::json!({
            "authenticated": false,
            "username": null,
            "token_source": null,
        }))
        .unwrap();
        assert!(status.token_store.is_none());
        assert!(status.legacy_token_file.is_none());
        assert!(!status.pumas_token_saved);
    }

    #[test]
    fn a_background_resolution_never_replaces_a_token_set_meanwhile() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use tokio::sync::RwLock;
        let f = fixture();
        f.memory.put(KIND, ACCOUNT, "hf_saved");
        let token = Arc::new(RwLock::new(None));
        let provenance = Arc::new(RwLock::new(HfTokenProvenance::default()));
        let generation = Arc::new(AtomicU64::new(0));

        super::super::resolve_in_background(
            f.credentials.clone(),
            token.clone(),
            provenance.clone(),
            generation.clone(),
        )
        .unwrap()
        .join()
        .unwrap();
        assert_eq!(
            token
                .blocking_read()
                .as_ref()
                .map(|t| t.expose().to_owned())
                .as_deref(),
            Some("hf_saved")
        );
        assert!(provenance.blocking_read().pumas_token_saved());

        // The user sets a token after the resolution started: it stays.
        let _changes = changes(&f.credentials);
        let pending = super::super::resolve_in_background(
            f.credentials.clone(),
            token.clone(),
            provenance.clone(),
            generation.clone(),
        )
        .unwrap();
        {
            let mut in_use = token.blocking_write();
            generation.fetch_add(1, Ordering::SeqCst);
            *in_use = Some(Secret::new("hf_set_by_user"));
        }
        drop(_changes);
        pending.join().unwrap();
        assert_eq!(
            token
                .blocking_read()
                .as_ref()
                .map(|t| t.expose().to_owned())
                .as_deref(),
            Some("hf_set_by_user")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_legacy_file_is_moved_but_its_target_is_reported() {
        let f = fixture();
        let target = f.legacy.parent().unwrap().join("dotfiles-hf-token");
        std::fs::write(&target, "hf_linked").unwrap();
        std::os::unix::fs::symlink(&target, &f.legacy).unwrap();

        let resolved = resolve(&f.credentials);

        assert_eq!(token(&resolved), Some("hf_linked"));
        assert_eq!(f.memory.get(KIND, ACCOUNT).as_deref(), Some("hf_linked"));
        assert!(target.exists());
        let notice = resolved.provenance.legacy_token_file.expect("reported");
        assert!(
            notice.reason.contains("it is a link to"),
            "{}",
            notice.reason
        );
        assert!(
            notice.reason.contains("dotfiles-hf-token"),
            "{}",
            notice.reason
        );
        // Signing out refuses rather than leave the target behind silently.
        assert!(clear(&f.credentials).is_err());
        assert!(target.exists());

        // With the target deleted, the dangling link no longer blocks it.
        std::fs::remove_file(&target).unwrap();
        clear(&f.credentials).unwrap();
        assert!(std::fs::symlink_metadata(&f.legacy).is_err());
    }

    #[test]
    fn startup_uses_the_file_without_reading_the_keychain() {
        let f = fixture();
        std::fs::write(&f.legacy, "hf_legacy").unwrap();
        f.memory.put(KIND, ACCOUNT, "hf_saved");
        // A keychain read would fail: the startup value must not need one.
        f.memory.set_unreachable(true);
        let start = resolve_without_keychain(&f.credentials);
        assert_eq!(token(&start), Some("hf_legacy"));
        assert_eq!(
            start.provenance.source,
            Some(HfTokenSource::PumasLegacyFile)
        );
        assert!(start.provenance.token_store.is_none());
        assert!(f.legacy.exists());
    }

    #[test]
    fn resolution_reports_whether_a_token_can_be_saved() {
        let f = fixture();
        f.memory.set_unreachable(true);
        let resolved = resolve(&f.credentials);
        assert!(matches!(
            resolved.provenance.token_store,
            Some(SecretStoreStatus::Unavailable { .. })
        ));
    }
}
