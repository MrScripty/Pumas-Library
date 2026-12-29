//! Library volumes: one library spanning more than one filesystem.
//!
//! A model moved to another volume has its home there: its weights, small
//! files and records are on that volume (ADR 0019). The library root on the
//! primary volume keeps a directory of the model with copies of its small
//! files and, for each weight, a symlink to it (a *placed file*, ADR 0013).
//!
//! - [`placement`] owns the placed-payload convention every walker shares.
//! - [`registry`] owns volume registration, identity and online state.
//! - [`journal`] owns move journals, payload manifests and verified copies.
//! - [`homes`] owns the files of a model whose home is another volume.
//! - [`filesystem`] owns what a volume's filesystem can hold, discovered from
//!   the operating system, and the probe a volume passes before a copy.
//! - [`mounts`] owns which mounted filesystems may be looked at.
//! - [`look`] owns reading a drive that was found, not added (ADR 0019 §8).
//! - [`finder`] owns the search for such drives and what it found.
//! - [`drive_lock`] owns the lock on a marked folder.
//! - [`alone`] owns opening a volume without the library it belongs to.
//! - [`main_drive`] owns the marker at the top of the library's own drive.
//!
//! The library-facing orchestration (held mutation, recovery, projection)
//! lives with `ModelLibrary` in `library/volumes.rs`.

pub(crate) mod alone;
pub(crate) mod drive_lock;
pub(crate) mod filesystem;
pub(crate) mod finder;
#[cfg(test)]
mod found_test_fixture;
pub(crate) mod homes;
pub(crate) mod journal;
pub(crate) mod look;
pub(crate) mod main_drive;
pub(crate) mod mounts;
pub(crate) mod placement;
pub(crate) mod registry;
mod types;

pub use mounts::MountSource;
pub use types::*;

/// Pumas-private state under the library root (registrations, journals,
/// manifests, staging for moves to the primary volume). Hidden, so library
/// walkers skip it.
pub(crate) const LIBRARY_STATE_DIR: &str = ".pumas-volumes";
/// Pumas-private directory at the root of a registered volume.
pub(crate) const VOLUME_STATE_DIR: &str = ".pumas-volume";
/// Published payloads, one directory per payload ID.
pub(crate) const PAYLOADS_DIR: &str = "payloads";
/// Private, never linked, copies in progress.
pub(crate) const STAGING_DIR: &str = "staging";
/// A volume's own library (ADR 0019 §1).
pub(crate) const VOLUME_LIBRARY_DIR: &str = "library";
/// The index at the root of every library.
pub(crate) const INDEX_FILENAME: &str = "models.db";
/// Move journals under [`LIBRARY_STATE_DIR`].
pub(crate) const MOVES_DIR: &str = "moves";
/// Under [`LIBRARY_STATE_DIR`]: the records and small files of the models that
/// went with a forgotten volume.
pub(crate) const FORGOTTEN_DIR: &str = "forgotten";
/// The registration file under [`LIBRARY_STATE_DIR`].
pub(crate) const REGISTRY_FILENAME: &str = "volumes.json";
/// The marker naming a volume, under [`VOLUME_STATE_DIR`].
pub(crate) const MARKER_FILENAME: &str = "volume.json";

/// The volume ID of the library root's own filesystem.
pub const PRIMARY_VOLUME_ID: &str = "primary";

/// How reports and reasons name the primary volume: the one holding the
/// library root, every model's records and the library database.
pub(crate) const PRIMARY_VOLUME_LABEL: &str = "Main volume";

/// The current report shape of [`LibraryVolumesReport`].
pub const LIBRARY_VOLUMES_CONTRACT_VERSION: u32 = 1;

/// A byte count as reasons show it (`5.1 GiB`).
pub(crate) fn bytes_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
