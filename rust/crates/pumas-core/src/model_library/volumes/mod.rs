//! Library volumes: one library spanning more than one filesystem.
//!
//! A model's directory and records always stay under the library root on the
//! primary volume. Moving a model to another volume moves its weight files
//! to that registered volume and leaves, at each moved path, a symlink to the
//! verified copy (a *placed payload*). See ADR 0013 for the decision and its alternatives.
//!
//! - [`placement`] owns the placed-payload convention every walker shares.
//! - [`registry`] owns volume registration, identity and online state.
//! - [`journal`] owns move journals, payload manifests and verified copies.
//! - [`filesystem`] owns what a volume's filesystem can hold, discovered from
//!   the operating system, and the probe a volume passes before a copy.
//!
//! The library-facing orchestration (held mutation, recovery, projection)
//! lives with `ModelLibrary` in `library/volumes.rs`.

pub(crate) mod filesystem;
pub(crate) mod journal;
pub(crate) mod placement;
pub(crate) mod registry;
mod types;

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
/// Move journals under [`LIBRARY_STATE_DIR`].
pub(crate) const MOVES_DIR: &str = "moves";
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
