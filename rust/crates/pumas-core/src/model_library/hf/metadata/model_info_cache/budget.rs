//! Final-file admission for this cache family only. No download custody.
//!
//! Detail records have no count or byte limit of their own: they share the
//! one HF cache size bound (`hf::cache_bound`), which evicts the oldest
//! records across every store after each write.
use super::{invalid, valid_observation, Observation, CACHE_LIMIT};
use crate::{
    metadata::{AtomicJsonTarget, AtomicPublication},
    PumasError, Result,
};
use cap_std::fs::{Dir, OpenOptions};
use chrono::Utc;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

struct Entry {
    name: PathBuf,
    bytes: u64,
}

/// Whether `name` is a detail record's file name.
pub(in crate::model_library::hf) fn owned_name(name: &str) -> bool {
    name.strip_prefix("hf_")
        .and_then(|name| name.strip_suffix("_metadata_v1.json"))
        .is_some_and(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn known_observation(name: &str, observation: &Observation) -> bool {
    if name != super::observation_file_name(&observation.url, observation.seen_with()) {
        return false;
    }
    let Ok(url) = url::Url::parse(&observation.url) else {
        return false;
    };
    let Some((_, repo)) = observation.url.rsplit_once("/models/") else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && super::validate_hf_repo_id(repo).is_ok()
        && valid_observation(observation, &observation.url, repo)
        && (observation.body.is_some() || observation.blocked_until.is_some())
        && observation.validated_at.is_none_or(|at| at <= Utc::now())
}

fn read_observation(root: &Dir, name: &Path, expected_bytes: u64) -> Result<Option<Observation>> {
    if expected_bytes > CACHE_LIMIT {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        ._cap_fs_ext_follow(cap_primitives::fs::FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = root.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("HF metadata cache entry changed kind"));
    }
    let mut bytes = Vec::new();
    file.take(expected_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected_bytes {
        return Err(invalid("HF metadata cache entry changed size"));
    }
    Ok(serde_json::from_slice::<Observation>(&bytes).ok())
}

fn scan(root: &Dir) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in root.entries()? {
        let item = item?;
        let name = item.file_name();
        if !name.to_str().is_some_and(owned_name) {
            continue;
        }
        let metadata = root.symlink_metadata(&name)?;
        if !metadata.is_file() {
            return Err(invalid(
                "HF metadata cache contains a nonregular detail entry",
            ));
        }
        entries.push(Entry {
            name: PathBuf::from(&name),
            bytes: metadata.len(),
        });
    }
    Ok(entries)
}

pub(super) fn usage(path: &Path) -> Result<(usize, u64)> {
    let root = crate::platform::capability_fs::open_directory(path)?;
    let entries = scan(&root)?;
    Ok((
        entries.len(),
        entries.iter().try_fold(0_u64, |total, entry| {
            total
                .checked_add(entry.bytes)
                .ok_or_else(|| invalid("HF metadata cache byte accounting overflow"))
        })?,
    ))
}

/// Whether the size bound may evict the detail file `name` (`bytes` long)
/// in `root`: only an admitted observation outside an active cooldown, the
/// same rule `publish` uses to replace one. A record in a cooldown keeps its
/// backoff, and corrupt, foreign or future-version files are left untouched;
/// they still count against the bound.
pub(in crate::model_library::hf) fn evictable(root: &Dir, name: &str, bytes: u64) -> bool {
    owned_name(name)
        && read_observation(root, Path::new(name), bytes)
            .ok()
            .flatten()
            .is_some_and(|observation| {
                known_observation(name, &observation)
                    && observation
                        .blocked_until
                        .is_none_or(|until| until <= Utc::now())
            })
}

// Read-only discovery reuses this family's filename, handle and identity
// admission. The size bound limits how much there is to read.
pub(super) fn visit_observations(
    path: &Path,
    mut visit: impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    let root = crate::platform::capability_fs::open_directory(path)?;
    let entries = scan(&root)?;
    for entry in entries {
        if let Some(observation) = read_observation(&root, &entry.name, entry.bytes)? {
            if entry
                .name
                .to_str()
                .is_some_and(|name| known_observation(name, &observation))
            {
                visit(observation)?;
            }
        }
    }
    Ok(())
}

pub(super) fn discard(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("HF metadata cache needs a parent"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| owned_name(name))
        .ok_or_else(|| invalid("Invalid HF metadata cache filename"))?;
    let root = crate::platform::capability_fs::open_directory(parent)?;
    let metadata = match root.symlink_metadata(name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    if !metadata.is_file() {
        return Err(invalid("HF metadata cache target is nonregular"));
    }
    // Invalidation needs only its exact admitted target, not a directory-wide
    // capacity scan: a full/foreign directory cannot suppress no-store/denial policy.
    if !read_observation(&root, Path::new(name), metadata.len())?
        .is_some_and(|observation| known_observation(name, &observation))
    {
        return Err(invalid(
            "HF metadata cache target is a protected observation",
        ));
    }
    root.remove_file(name)?;
    Ok(())
}

/// Publish one record. Only its own target is checked: an existing target
/// must be an admitted record that is not in an active cooldown. The caller
/// enforces the shared size bound afterwards.
pub(super) fn publish(path: &Path, observation: &Observation) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("HF metadata cache needs a parent"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| owned_name(name))
        .ok_or_else(|| invalid("Invalid HF metadata cache filename"))?;
    if !known_observation(name, observation) {
        return Err(invalid(
            "HF metadata cache publication is not an admitted observation",
        ));
    }
    let bytes = serde_json::to_vec_pretty(observation)?.len() as u64;
    if bytes > CACHE_LIMIT {
        return Err(invalid(
            "HF metadata cache record exceeds the record size limit",
        ));
    }
    let root = crate::platform::capability_fs::open_directory(parent)?;
    match root.symlink_metadata(name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(metadata) => {
            let replaceable = metadata.is_file()
                && read_observation(&root, Path::new(name), metadata.len())?.is_some_and(|old| {
                    known_observation(name, &old)
                        && old.blocked_until.is_none_or(|until| until <= Utc::now())
                });
            if !replaceable {
                return Err(invalid(
                    "HF metadata cache target is a protected observation",
                ));
            }
        }
    }
    // Reuse the existing held-directory atomic publisher. This directly held
    // cache directory is the authority; its display path grants no extra access.
    let target = AtomicJsonTarget::from_capability(
        root,
        std::ffi::OsStr::new(name),
        path.to_path_buf(),
        || Ok(true),
    )?;
    match target
        .publish_json(observation)
        .map_err(|failure| failure.into_error())?
    {
        AtomicPublication::Durable => Ok(()),
        AtomicPublication::PublishedDurabilityUnknown { error }
        | AtomicPublication::VisibilityUnknown { error, .. } => Err(PumasError::Other(format!(
            "HF metadata cache publication uncertain: {error}"
        ))),
    }
}
