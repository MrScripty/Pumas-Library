//! The installs of a connector's executable: one directory per install with
//! its receipt, the one that runs (`current`), and the one before it
//! (`previous`), which the user can go back to. Source builds and downloads
//! share this layout, so a connector runs either the same way.

use crate::version_manager::{sync_native_directory, sync_native_file, sync_native_tree};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The install record of a connector's executable: a development build
/// ([`crate::source_build::build_and_install`]), a published release
/// ([`crate::release_binary::install`]) or a publisher's own download
/// ([`crate::release_binary::direct::install`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBuildReceipt {
    /// `development` for a build from a repository ref, `release` for a
    /// published release, `download` for a file from the publisher's site.
    pub source: String,
    /// Empty for a download, whose site names no repository.
    pub repo: String,
    /// The branch a development build was listed at, or a release's tag.
    /// Empty for a download.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// The commit built, or the one a release's tag points at. Empty for a
    /// download.
    pub commit: String,
    /// The Go a development build ran; empty for a program Pumas did not
    /// build.
    pub go_version: String,
    /// The `go.mod` `go` line a development build was checked against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_mod_go: Option<String>,
    /// The file a release or download install is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// Where a download came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What the installed executable answered when asked for its version
    /// (for one that cannot be asked, what its site names it). Absent in
    /// installs made before Pumas asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// SHA-256 of the installed executable, lowercase hex.
    pub sha256: String,
    pub built_at: String,
    /// The executable's path.
    pub executable: PathBuf,
}

const RECEIPT: &str = "receipt.json";
const CURRENT: &str = "current";
const PREVIOUS: &str = "previous";

/// How long a new executable has to answer its version request. It answers
/// in milliseconds; the first start of a new file can wait for a virus
/// scanner to read all of it.
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);
/// The most of an answer that is read: a version is one short line.
const VERSION_MAX_BYTES: u64 = 4096;
const VERSION_MAX_CHARS: usize = 128;

/// The install a connector runs now, verified against its receipt's digest.
pub fn installed(install_root: &Path) -> Result<Option<SourceBuildReceipt>, String> {
    read_pointer(install_root, CURRENT)?
        .map(|id| read_install(install_root, &id))
        .transpose()
}

/// The install the running one replaced, when it is still whole.
pub fn previous(install_root: &Path) -> Option<SourceBuildReceipt> {
    let id = read_pointer(install_root, PREVIOUS).ok().flatten()?;
    if read_pointer(install_root, CURRENT).ok().flatten().as_ref() == Some(&id) {
        return None;
    }
    read_install(install_root, &id).ok()
}

/// Make the previous install the one that runs, once it has started and
/// answered `version_args`. The install it replaces becomes the previous
/// one, so this can be undone the same way. `cancel` ends the wait for the
/// answer, and the program with it.
pub fn restore_previous(
    install_root: &Path,
    version_args: &[String],
    cancel: &AtomicBool,
) -> Result<SourceBuildReceipt, String> {
    let id =
        read_pointer(install_root, PREVIOUS)?.ok_or("there is no earlier install to go back to")?;
    let receipt = read_install(install_root, &id)?;
    ask_version(&receipt.executable, version_args, cancel)
        .map_err(|reason| format!("the earlier install cannot run: {reason}"))?;
    switch_to(install_root, &id)?;
    Ok(receipt)
}

/// A new install to [`publish`].
#[derive(Debug, Clone)]
pub(crate) struct NewInstall {
    pub install_root: PathBuf,
    /// Its directory: the commit of a build, or the SHA-256 of a program
    /// that was published. A build and a release of one commit are different
    /// files, so they must not share one.
    pub id: String,
    /// The executable's file name.
    pub entry: String,
    /// The executable, outside the install root.
    pub from: PathBuf,
    /// The SHA-256 that was checked; a staged copy that differs is refused.
    pub expected: Option<String>,
    /// Asks the executable for its version ([`ask_version`]).
    pub version_args: Vec<String>,
    /// Files kept beside the executable, by name.
    pub notices: Vec<(String, PathBuf)>,
}

/// What [`publish`] staged, for the receipt.
pub(crate) struct Staged {
    pub sha256: String,
    pub version: Option<String>,
    /// Where the executable will be.
    pub executable: PathBuf,
}

/// Install `new` with the receipt `receipt` makes, and make it the install
/// that runs. Nothing is replaced before the new executable is whole, has
/// the checked SHA-256, and has started and answered its version request,
/// nor before it is on the disk, so a power cut leaves one that runs.
/// The install that ran before is kept to go back to; older ones go.
/// `cancel` ends the wait for the answer, and the program with it.
pub(crate) fn publish(
    new: &NewInstall,
    cancel: &AtomicBool,
    receipt: impl FnOnce(Staged) -> SourceBuildReceipt,
) -> Result<SourceBuildReceipt, String> {
    let NewInstall {
        install_root, id, ..
    } = new;
    if !is_install_id(id) {
        return Err(format!("{id:?} is not a full commit id or SHA-256"));
    }
    let staging = install_root.join(format!(".{id}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    let result = stage(new, &staging, cancel, receipt).and_then(|receipt| {
        let dir = install_root.join(id);
        let _ = std::fs::remove_dir_all(&dir);
        rename(&staging, &dir).map_err(failed)?;
        sync_native_directory(install_root).map_err(unsynced)?;
        switch_to(install_root, id)?;
        Ok(receipt)
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    } else {
        prune(install_root);
    }
    result
}

fn failed(error: std::io::Error) -> String {
    format!("the install failed: {error}")
}

fn unsynced(error: pumas_library::PumasError) -> String {
    format!("the install failed: it cannot be written to the disk: {error}")
}

fn stage(
    new: &NewInstall,
    staging: &Path,
    cancel: &AtomicBool,
    receipt: impl FnOnce(Staged) -> SourceBuildReceipt,
) -> Result<SourceBuildReceipt, String> {
    let entry = &new.entry;
    std::fs::create_dir_all(staging).map_err(failed)?;
    let staged = staging.join(entry);
    std::fs::copy(&new.from, &staged).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(failed)?;
    }
    let sha256 = sha256_file(&staged).map_err(failed)?;
    if let Some(expected) = new
        .expected
        .as_ref()
        .filter(|expected| **expected != sha256)
    {
        return Err(format!(
            "the staged {entry} has SHA-256 {sha256}, not the {expected} checked; it was not \
             installed"
        ));
    }
    for (name, from) in &new.notices {
        if name == entry || name == RECEIPT {
            return Err(format!("a notice may not be named {name}"));
        }
        std::fs::copy(from, staging.join(name)).map_err(failed)?;
    }
    // Before it runs: a virus scanner can hold a program that just did.
    sync_native_tree(staging).map_err(unsynced)?;
    let version = ask_version(&staged, &new.version_args, cancel)
        .map_err(|reason| format!("the new {entry} was not installed: {reason}"))?;
    let receipt = receipt(Staged {
        sha256,
        version,
        executable: new.install_root.join(&new.id).join(entry),
    });
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(|error| error.to_string())?;
    let record = staging.join(RECEIPT);
    std::fs::write(&record, bytes).map_err(failed)?;
    sync_native_file(&record).map_err(unsynced)?;
    sync_native_directory(staging).map_err(unsynced)?;
    Ok(receipt)
}

/// Point `current` at `id`, after pointing `previous` at the install it
/// replaces. Between the two writes both name the same install, which reads
/// as having no previous one.
fn switch_to(install_root: &Path, id: &str) -> Result<(), String> {
    let replaced = read_pointer(install_root, CURRENT)
        .ok()
        .flatten()
        .filter(|current| current != id && read_install(install_root, current).is_ok());
    if let Some(replaced) = &replaced {
        write_pointer(install_root, PREVIOUS, replaced)?;
    }
    write_pointer(install_root, CURRENT, id)
}

/// Remove every install that is neither the current nor the previous one.
/// Only directories this module named are touched.
fn prune(install_root: &Path) {
    let kept: Vec<String> = [CURRENT, PREVIOUS]
        .into_iter()
        .filter_map(|pointer| read_pointer(install_root, pointer).ok().flatten())
        .collect();
    let Ok(entries) = std::fs::read_dir(install_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // A quit can leave a staging directory behind.
        let staging = name
            .strip_prefix('.')
            .and_then(|name| name.strip_suffix(".staging"))
            .is_some_and(is_install_id);
        if staging || (is_install_id(&name) && !kept.contains(&name)) {
            if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!("the old install {name} was not removed: {error}");
            }
        }
    }
}

fn read_pointer(install_root: &Path, name: &str) -> Result<Option<String>, String> {
    let id = match std::fs::read_to_string(install_root.join(name)) {
        Ok(id) => id.trim().to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("the install record cannot be read: {error}")),
    };
    if !is_install_id(&id) {
        return Err("the install record names no install".into());
    }
    Ok(Some(id))
}

fn write_pointer(install_root: &Path, name: &str, id: &str) -> Result<(), String> {
    let pointer = install_root.join(format!("{name}.tmp"));
    std::fs::write(&pointer, id).map_err(failed)?;
    sync_native_file(&pointer).map_err(unsynced)?;
    std::fs::rename(&pointer, install_root.join(name)).map_err(failed)?;
    // The pointer is in use from here on, so this is no failed install.
    if let Err(error) = sync_native_directory(install_root) {
        tracing::warn!("the install record {name} may not survive a power cut: {error}");
    }
    Ok(())
}

fn read_install(install_root: &Path, id: &str) -> Result<SourceBuildReceipt, String> {
    let receipt: SourceBuildReceipt = std::fs::read(install_root.join(id).join(RECEIPT))
        .map_err(|error| format!("the install receipt cannot be read: {error}"))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("the install receipt does not decode: {error}"))
        })?;
    let digest = sha256_file(&receipt.executable)
        .map_err(|error| format!("the installed executable cannot be read: {error}"))?;
    if digest != receipt.sha256 {
        return Err(format!(
            "the installed executable's SHA-256 is {digest}, not the {} its receipt records; install again",
            receipt.sha256
        ));
    }
    Ok(receipt)
}

/// Rename a directory whose executable has just run. On Windows a scanner
/// can hold a file open for a moment after its process ended.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    for _ in 0..20 {
        match std::fs::rename(from, to) {
            // Access denied, or in use by another program.
            Err(error) if matches!(error.raw_os_error(), Some(5 | 32)) => {
                std::thread::sleep(Duration::from_millis(250));
            }
            result => return result,
        }
    }
    std::fs::rename(from, to)
}

/// Run `executable` with `args` and return the first line it prints, or why
/// it did not start and answer. It gets no input, no environment of the
/// user's, and an empty directory as its home. No `args`: nothing is run.
/// It does not outlive the wait, which `cancel` ends early.
pub(crate) fn ask_version(
    executable: &Path,
    args: &[String],
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    let home =
        tempfile::tempdir().map_err(|error| format!("no scratch directory for it: {error}"))?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(home.path())
        .env_clear()
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// No console window for a console program.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        command.env("USERPROFILE", home.path());
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
    }
    let deadline = Instant::now() + VERSION_TIMEOUT;
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            // Another thread that is starting a process can still hold the
            // file this one was just written through.
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("it did not start: {error}")),
        }
    };
    let (send, answer) = std::sync::mpsc::channel();
    if let Some(output) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = output.take(VERSION_MAX_BYTES).read_to_end(&mut text);
            let _ = send.send(text);
        });
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if cancel.load(Ordering::SeqCst) => {
                break Err("the install was cancelled".to_owned())
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                break Err(format!(
                    "it did not answer its version request within {} seconds",
                    VERSION_TIMEOUT.as_secs()
                ))
            }
            Err(error) => break Err(format!("it could not be waited for: {error}")),
        }
    };
    let status = match status {
        Ok(status) => status,
        Err(reason) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
    };
    if !status.success() {
        return Err(format!("its version request failed ({status})"));
    }
    let left = deadline.saturating_duration_since(Instant::now());
    let text = answer
        .recv_timeout(left)
        .map_err(|_| "its version answer did not end".to_owned())?;
    String::from_utf8_lossy(&text)
        .lines()
        .next()
        .and_then(clean_version)
        .map(Some)
        .ok_or_else(|| "it printed no version".to_owned())
}

/// `text` as one short line that can be shown, or `None` when it holds none.
/// It comes from a program or a server.
pub(crate) fn clean_version(text: &str) -> Option<String> {
    let line: String = text
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(VERSION_MAX_CHARS)
        .collect();
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// A commit id, or the SHA-256 that names a download.
fn is_install_id(value: &str) -> bool {
    is_commit(value) || is_sha256(value)
}

fn is_lower_hex(value: &str) -> bool {
    value
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(crate) fn is_commit(value: &str) -> bool {
    value.len() == 40 && is_lower_hex(value)
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && is_lower_hex(value)
}

pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
#[path = "executable_installs_tests.rs"]
pub(crate) mod tests;
