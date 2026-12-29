//! The files of a model that has its home on another volume (ADR 0019 §1).
//!
//! The home, `<volume root>/.pumas-volume/library/<model id>/`, holds every
//! file of the model as a regular file. Its folder in the library on the main
//! drive holds copies of the small files, so that the model can be listed and
//! recognised while the volume is away, and a symbolic link for each weight.
//!
//! Files are only ever copied, read back and compared, or renamed. A file
//! that is on one side alone is copied to the other, never removed, and a
//! version that nobody chose to give up is set aside before it is replaced.

use super::journal::{
    copy_verified, hash_file, remove_file_if_present, replace_with_symlink, sync_dir, CopyControl,
    CopyError, ManifestFile, COPY_BUFFER,
};
use super::placement::{home_dir, placed_payload, scan_model_payload, PlacedCopy, PlacedTarget};
use super::LIBRARY_STATE_DIR;
use crate::error::{PumasError, Result};
use crate::metadata::{atomic_read_json, atomic_write_json};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// Records of what was last the same on both sides, under
/// [`LIBRARY_STATE_DIR`], one file per payload record.
const HOMES_DIR: &str = "homes";
/// Versions of small files that lost against another one, under
/// [`LIBRARY_STATE_DIR`], one folder per model.
const REPLACED_DIR: &str = "replaced";
const COPY_PREFIX: &str = ".pumas-copy-";
/// A weight written since is left for later: a program may still be at it.
const STILL_WRITTEN: std::time::Duration = std::time::Duration::from_secs(5 * 60);
pub(crate) const METADATA: &str = "metadata.json";
/// Room that a change of a library's database needs.
pub(crate) const DATABASE_BYTES: u64 = 1 << 20;
const OVERRIDES: &str = "overrides.json";

/// The size and time of a file, which tell whether it was written since.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    size: u64,
    /// Nanoseconds since 1970, negative before.
    modified: Option<i128>,
}

impl Stamp {
    pub(crate) fn of(metadata: &std::fs::Metadata) -> Self {
        let modified =
            metadata
                .modified()
                .ok()
                .map(|time| match time.duration_since(std::time::UNIX_EPOCH) {
                    Ok(after) => i128::try_from(after.as_nanos()).unwrap_or(i128::MAX),
                    Err(before) => {
                        -i128::try_from(before.duration().as_nanos()).unwrap_or(i128::MAX)
                    }
                });
        Self {
            size: metadata.len(),
            modified,
        }
    }
}

/// What both sides held when they were last the same.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Settled {
    #[serde(default)]
    files: BTreeMap<PathBuf, SettledFile>,
    /// Weights that were renamed with their folder and not read since.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    to_hash: BTreeSet<PathBuf>,
    /// Weights whose content is not the one recorded for them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub other_content: BTreeSet<PathBuf>,
    /// Weights of which both sides have another version, as they were when
    /// that was found. They are read again only when one of them changes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    different: BTreeMap<PathBuf, SettledFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct SettledFile {
    main: Stamp,
    home: Stamp,
}

impl Settled {
    fn path(library_root: &Path, payload_id: &str) -> PathBuf {
        library_root
            .join(LIBRARY_STATE_DIR)
            .join(HOMES_DIR)
            .join(format!("{payload_id}.json"))
    }

    /// Unreadable records are like none: the sides are compared again.
    pub(crate) fn read(library_root: &Path, payload_id: &str) -> Self {
        atomic_read_json(&Self::path(library_root, payload_id))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub(crate) fn write(&self, library_root: &Path, payload_id: &str) -> Result<()> {
        atomic_write_json(&Self::path(library_root, payload_id), self, false)
    }

    pub(crate) fn remove(library_root: &Path, payload_id: &str) -> Result<()> {
        remove_file_if_present(&Self::path(library_root, payload_id))
    }

    /// Whether `relative` in the folder `home` is as Pumas left it there.
    pub(crate) fn left_at_home(&self, relative: &Path, home: &Path) -> bool {
        self.files
            .get(relative)
            .is_some_and(|known| stamp(&home.join(relative)).is_ok_and(|now| now == known.home))
    }

    pub(crate) fn hash_later(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        self.to_hash.extend(files);
    }

    pub(crate) fn to_hash(&self) -> &BTreeSet<PathBuf> {
        &self.to_hash
    }

    pub(crate) fn hashed(&mut self, relative: &Path, other_content: bool) {
        self.to_hash.remove(relative);
        if other_content {
            self.other_content.insert(relative.to_path_buf());
        }
    }
}

/// The files of one model folder.
#[derive(Debug, Default)]
pub(crate) struct ModelFiles {
    /// Regular files that belong to the model, with whether each is a
    /// weight. Pumas's own records are not among them.
    pub regular: BTreeMap<PathBuf, bool>,
    pub placed: BTreeMap<PathBuf, PlacedTarget>,
    /// Links of other programs or people, and anything that is not a file.
    pub foreign: Vec<PathBuf>,
    /// A download into the folder is not finished.
    pub unfinished: bool,
}

impl ModelFiles {
    /// Whether both list the same files, whatever these hold.
    pub(crate) fn same_names(&self, other: &Self) -> bool {
        self.regular == other.regular
            && self.placed.keys().eq(other.placed.keys())
            && self.foreign == other.foreign
            && self.unfinished == other.unfinished
    }
}

/// Names Pumas keeps for itself in a model folder. Its records are at the
/// `top` only; a model may have files of those names further down.
fn own_name(name: &str, top: bool) -> bool {
    let record = name == METADATA
        || [METADATA, OVERRIDES].iter().any(|record| {
            name.strip_prefix(record)
                .is_some_and(|rest| rest == ".bak" || rest.ends_with(".tmp"))
        });
    name.starts_with(".pumas") || name.contains(".pumas-move-") || (top && record)
}

impl ModelFiles {
    pub(crate) fn read(dir: &Path) -> std::io::Result<Self> {
        let weights: BTreeSet<PathBuf> = scan_model_payload(dir)?
            .entries
            .iter()
            .map(|entry| entry.relative().to_path_buf())
            .collect();
        let mut files = Self::default();
        for entry in walkdir::WalkDir::new(dir).min_depth(1) {
            let entry = entry.map_err(std::io::Error::other)?;
            if entry.file_type().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy();
            if name == ".pumas_download" || name.ends_with(".part") {
                files.unfinished = true;
                continue;
            }
            if own_name(&name, entry.depth() == 1) {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(dir)
                .map_err(std::io::Error::other)?
                .to_path_buf();
            if entry.file_type().is_file() {
                let weight = weights.contains(&relative);
                files.regular.insert(relative, weight);
            } else if let Some(target) = placed_payload(entry.path()) {
                files.placed.insert(relative, target);
            } else {
                files.foreign.push(relative);
            }
        }
        Ok(files)
    }

    fn weight(&self, relative: &Path) -> bool {
        self.regular.get(relative).copied().unwrap_or(false)
    }
}

/// Bytes of the files that [`copy_missing`] would copy from `from` to `to`.
pub(crate) fn missing_bytes(from: &Path, files: &ModelFiles, to: &Path) -> u64 {
    files
        .regular
        .keys()
        .filter(|relative| std::fs::symlink_metadata(to.join(relative)).is_err())
        .filter_map(|relative| std::fs::metadata(from.join(relative)).ok())
        .map(|metadata| metadata.len())
        .sum()
}

pub(crate) fn copy_problem(error: CopyError) -> PumasError {
    match error {
        CopyError::Io(error) => error,
        CopyError::Cancelled => PumasError::Other("the copy was cancelled".into()),
        CopyError::SourceChanged(why) | CopyError::Mismatch(why) => PumasError::Other(why),
    }
}

/// What a copy may take the place of.
#[derive(Debug, Clone, Copy)]
pub(crate) enum InPlaceOf {
    /// Nothing: the name is new.
    Nothing,
    /// A symbolic link, or nothing.
    Link,
    /// The file that looked like this.
    File(Stamp),
}

pub(crate) fn exists(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// Fail when a copy of `size` bytes of `source` in `to` leaves no room for the
/// database. The drive may come from anyone, and so may the size of what it
/// calls small.
pub(crate) fn require_space(size: u64, source: &Path, to: &Path) -> Result<()> {
    match fs2::available_space(to) {
        Ok(free) if free < size.saturating_add(DATABASE_BYTES) => Err(PumasError::io_with_path(
            std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                format!(
                    "a copy of {} takes {}, and {} is free",
                    source.display(),
                    super::bytes_text(size),
                    super::bytes_text(free)
                ),
            ),
            to,
        )),
        _ => Ok(()),
    }
}

/// Copy `relative` of the folder `from` into the existing folder `to`. The
/// copy is synced, read back and compared before it takes the name. The answer
/// says how it looked then, so that one written since is told.
pub(crate) fn copy_file(
    from: &Path,
    to: &Path,
    relative: &Path,
    in_place_of: InPlaceOf,
) -> Result<Stamp> {
    let target = to.join(relative);
    let parent = target.parent().unwrap_or(to);
    require_real_folders(to, relative.parent().unwrap_or(Path::new("")))?;
    let temporary = parent.join(format!("{COPY_PREFIX}{}", uuid::Uuid::new_v4()));
    let source = from.join(relative);
    let size = std::fs::metadata(&source).map_or(0, |file| file.len());
    require_space(size, &source, to)?;
    let copied = copy_verified(&source, &temporary, to, None, &CopyControl::default())
        .map_err(copy_problem)
        .and_then(|_| {
            let written = stamp(&temporary)?;
            let expected = match in_place_of {
                InPlaceOf::Nothing => !exists(&target),
                InPlaceOf::Link => {
                    !exists(&target)
                        || std::fs::symlink_metadata(&target).is_ok_and(|now| now.is_symlink())
                }
                InPlaceOf::File(before) => std::fs::symlink_metadata(&target)
                    .is_ok_and(|now| now.is_file() && Stamp::of(&now) == before),
            };
            if !expected {
                return Err(PumasError::Other(format!(
                    "{} was written meanwhile and is kept",
                    target.display()
                )));
            }
            match in_place_of {
                InPlaceOf::Nothing => rename_new(&temporary, &target),
                InPlaceOf::Link | InPlaceOf::File(_) => std::fs::rename(&temporary, &target),
            }
            .map_err(|error| PumasError::io_with_path(error, &target))?;
            sync_up(parent, to)?;
            Ok(written)
        });
    if copied.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    copied
}

/// Give the synced file `from`, on the same drive, the name `relative` in the
/// folder `home`, where that is free.
pub(crate) fn take_name(from: &Path, home: &Path, relative: &Path) -> Result<()> {
    require_real_folders(home, relative.parent().unwrap_or(Path::new("")))?;
    let target = home.join(relative);
    let parent = target.parent().unwrap_or(home);
    if parent != home {
        std::fs::create_dir_all(parent).map_err(|error| PumasError::io_with_path(error, parent))?;
    }
    if exists(&target) {
        return Err(PumasError::Other(format!(
            "{} was written meanwhile and is kept",
            target.display()
        )));
    }
    rename_new(from, &target).map_err(|error| PumasError::io_with_path(error, &target))?;
    sync_up(parent, home)
}

/// Every folder of `below` under `top` that exists is a folder, not a link to
/// one: a link leads out of the place these files belong to.
pub(crate) fn require_real_folders(top: &Path, below: &Path) -> Result<()> {
    let mut folder = top.to_path_buf();
    for name in below.components() {
        folder.push(name);
        match std::fs::symlink_metadata(&folder) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(_) => {
                return Err(PumasError::Other(format!(
                    "{} is not a folder but a link or a file",
                    folder.display()
                )))
            }
            Err(error) => return Err(PumasError::io_with_path(error, &folder)),
        }
    }
    Ok(())
}

/// Where versions of the files of `model_id` that were replaced are kept.
pub(crate) fn replaced_dir(library_root: &Path, model_id: &str) -> PathBuf {
    let mut dir = library_root.join(LIBRARY_STATE_DIR).join(REPLACED_DIR);
    dir.extend(model_id.split('/'));
    dir
}

/// Keep a copy of `relative` of the folder `from` in `aside`, beside the ones
/// kept there before.
fn set_aside(from: &Path, relative: &Path, aside: &Path) -> Result<()> {
    std::fs::create_dir_all(aside).map_err(|error| PumasError::io_with_path(error, aside))?;
    let source = from.join(relative);
    let mut name = relative.as_os_str().to_owned();
    for count in 2_u64.. {
        let kept = aside.join(&name);
        if !exists(&kept) {
            copy_verified(&source, &kept, aside, None, &CopyControl::default())
                .map_err(copy_problem)?;
            return sync_up(kept.parent().unwrap_or(aside), aside);
        }
        if kept.is_file() && same_content(&source, &kept, &CopyControl::default())? {
            return Ok(());
        }
        name = relative.as_os_str().to_owned();
        name.push(format!(".{count}"));
    }
    Ok(())
}

/// Keep `records` of a model, which another version replaces, as a file in
/// `aside`.
pub(crate) fn keep_records(aside: &Path, records: &serde_json::Value) -> Result<()> {
    std::fs::create_dir_all(aside).map_err(|error| PumasError::io_with_path(error, aside))?;
    for count in 1_u64.. {
        let name = match count {
            1 => "records.json".to_string(),
            _ => format!("records.json.{count}"),
        };
        let kept = aside.join(&name);
        let same = || {
            std::fs::read(&kept)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .as_ref()
                == Some(records)
        };
        if !exists(&kept) || same() {
            return write_json(aside, &name, records);
        }
    }
    Ok(())
}

/// Sync `dir` and the folders above it up to `top`: any may be new.
fn sync_up(dir: &Path, top: &Path) -> Result<()> {
    for folder in dir.ancestors().take_while(|folder| folder.starts_with(top)) {
        sync_dir(folder)?;
    }
    Ok(())
}

/// Write `value` as `relative` of the existing folder `dir` when it is not
/// that already.
pub(crate) fn write_json(dir: &Path, name: &str, value: &serde_json::Value) -> Result<()> {
    let path = dir.join(name);
    if std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .as_ref()
        == Some(value)
    {
        return Ok(());
    }
    let temporary = dir.join(format!("{COPY_PREFIX}{}", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(value)?;
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, &bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::read(&temporary))
        .and_then(|back| {
            if back == bytes {
                std::fs::rename(&temporary, &path)
            } else {
                Err(std::io::Error::other("it read back differently"))
            }
        });
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(PumasError::io_with_path(error, &path));
    }
    sync_dir(dir)
}

pub(crate) fn same_content(left: &Path, right: &Path, control: &CopyControl) -> Result<bool> {
    shared_content(left, right, control).map(|shared| shared.is_some())
}

/// Whether `copy` is the beginning of `source`, or all of it: a copy that was
/// cut off, and no other version of the file.
pub(crate) fn is_beginning_of(copy: &Path, source: &Path, control: &CopyControl) -> Result<bool> {
    use std::io::Read;
    let open = |path: &Path| {
        std::fs::File::open(path).map_err(|error| PumasError::io_with_path(error, path))
    };
    let bytes = |file: &std::fs::File, path: &Path| {
        file.metadata()
            .map(|metadata| metadata.len())
            .map_err(|error| PumasError::io_with_path(error, path))
    };
    let (mut copied, mut whole) = (open(copy)?, open(source)?);
    let mut left = bytes(&copied, copy)?;
    if bytes(&whole, source)? < left {
        return Ok(false);
    }
    let (mut here, mut there) = (vec![0; COPY_BUFFER], vec![0; COPY_BUFFER]);
    while left > 0 {
        if control.cancelled() {
            return Err(copy_problem(CopyError::Cancelled));
        }
        let part = usize::try_from(left).map_or(COPY_BUFFER, |left| left.min(COPY_BUFFER));
        copied
            .read_exact(&mut here[..part])
            .map_err(|error| PumasError::io_with_path(error, copy))?;
        whole
            .read_exact(&mut there[..part])
            .map_err(|error| PumasError::io_with_path(error, source))?;
        if here[..part] != there[..part] {
            return Ok(false);
        }
        left -= part as u64;
    }
    Ok(true)
}

/// The size and hash of two files, when they are the same.
fn shared_content(
    left: &Path,
    right: &Path,
    control: &CopyControl,
) -> Result<Option<(u64, String)>> {
    let size = |path: &Path| {
        std::fs::metadata(path)
            .map(|metadata| metadata.len())
            .map_err(|error| PumasError::io_with_path(error, path))
    };
    let bytes = size(left)?;
    if bytes != size(right)? {
        return Ok(None);
    }
    let hash = |path: &Path| hash_file(path, control).map_err(copy_problem);
    let hashed = hash(left)?;
    Ok((hashed == hash(right)?).then_some((bytes, hashed)))
}

/// Which version of a file that differs is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// The one that was written since both were last the same. When both were,
    /// or nothing tells, the home's.
    Written,
    /// The main drive's: a person chose it.
    Main,
}

/// What [`settle`] did and found.
#[derive(Debug, Default)]
pub(crate) struct Settling {
    /// Weights of the main drive that the home does not have. They are copied
    /// there by themselves, which can take long.
    pub added: Vec<PathBuf>,
    /// The main drive has a weight that the home has too. Whether they are the
    /// same was not looked at.
    pub to_compare: bool,
    /// Why a weight that the home has too cannot become a link now.
    pub blocked: Vec<(PathBuf, String)>,
    /// Weights that both sides have with the same content. The one in the main
    /// drive's folder can become a link.
    pub equal: Vec<EqualWeight>,
    /// Files of the main drive that differ from the home's. Both stay.
    pub conflicting: Vec<PathBuf>,
    /// The home has a file, or a version of one, that it did not have when both
    /// sides were last the same.
    pub home_written: bool,
}

#[derive(Debug)]
pub(crate) struct EqualWeight {
    pub file: ManifestFile,
    /// The main drive's file before it was read.
    pub before: Option<Seen>,
    /// The home's file before it was read.
    pub at_home: Option<Look>,
}

/// Fail unless `copy` is a file of `size` bytes: the last look before the
/// original is replaced by a link to it. Another program may have taken it
/// away since it was made.
pub(crate) fn require_copy(copy: &Path, size: u64) -> Result<()> {
    if std::fs::symlink_metadata(copy).is_ok_and(|now| now.is_file() && now.len() == size) {
        return Ok(());
    }
    Err(PumasError::Other(format!(
        "the copy {} is missing or incomplete, so the original was kept",
        copy.display()
    )))
}

/// Put a link to `target` in the place of the weight `source`, unless one of
/// them is no longer the file that it was before its content was read: the
/// source `before`, the target `at_home`. `false` when it was left there.
pub(crate) fn link_unchanged(
    source: &Path,
    target: &Path,
    before: Option<&Seen>,
    at_home: Option<&Look>,
) -> Result<bool> {
    if before.is_none()
        || seen(source).as_ref() != before
        || at_home.is_none()
        || look(target).as_ref() != at_home
    {
        return Ok(false);
    }
    let size =
        std::fs::metadata(source).map_err(|error| PumasError::io_with_path(error, source))?;
    require_copy(target, size.len())?;
    replace_with_symlink(source, target, "home")?;
    Ok(true)
}

pub(crate) type Seen = (Stamp, Option<super::journal::FileIdentity>);

/// A file as it was, to see whether it still is.
pub(crate) fn seen(path: &Path) -> Option<Seen> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    metadata.is_file().then(|| {
        (
            Stamp::of(&metadata),
            super::journal::file_identity(&metadata),
        )
    })
}

/// Size, time of writing and, on Unix, time of change. Without the number of
/// the file: on FAT and exFAT, Linux may give it another one while it is read.
pub(crate) type Look = (Stamp, Option<(i64, i64)>);

/// A file on a volume as it was, to see whether it still is.
pub(crate) fn look(path: &Path) -> Option<Look> {
    seen(path).map(|(stamp, file)| (stamp, file.map(|file| (file.ctime, file.ctime_nsec))))
}

/// Whether `path` is still the file it was `before`, on a volume that may have
/// been connected again since.
pub(crate) fn is_still(path: &Path, before: &Seen) -> bool {
    seen(path).is_some_and(|now| {
        now.0 == before.0
            && match (&before.1, &now.1) {
                (Some(before), Some(now)) => before.same_on_volume(now),
                (None, None) => true,
                _ => false,
            }
    })
}

pub(crate) fn may_still_be_written(path: &Path) -> bool {
    !std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|written| written.elapsed().is_ok_and(|age| age >= STILL_WRITTEN))
}

/// Make the model folder `main` and the home `home` hold the same small
/// files, and `main` a link for each weight. Running it again changes
/// nothing. A weight that is only in `main` is told and left there. With
/// `compare_weights`, one that is on both sides is read, and told when both
/// are the same. A version that lost although it was written
/// too is kept in `aside`.
pub(crate) fn settle(
    main: &Path,
    home: &Path,
    settled: &mut Settled,
    keep: Use,
    compare_weights: bool,
    aside: &Path,
    control: &CopyControl,
) -> Result<Settling> {
    let small = CopyControl::default();
    remove_old_copies(main);
    remove_old_copies(home);
    let read =
        |dir: &Path| ModelFiles::read(dir).map_err(|error| PumasError::io_with_path(error, dir));
    let (here, there) = (read(main)?, read(home)?);
    let mut result = Settling::default();
    if here.unfinished || there.unfinished {
        return Ok(result);
    }
    let names: BTreeSet<&PathBuf> = here.regular.keys().chain(there.regular.keys()).collect();
    let foreign: HashSet<&PathBuf> = here.foreign.iter().collect();
    for relative in names {
        let (in_main, in_home) = (main.join(relative), home.join(relative));
        let on_main = here.regular.contains_key(relative);
        let at_home = there.regular.contains_key(relative);
        if at_home && !on_main && (foreign.contains(relative) || here.placed.contains_key(relative))
        {
            if here.placed.contains_key(relative) && there.weight(relative) {
                link(&in_main, &in_home, main)?;
            }
            continue;
        }
        // A name that is not listed and still leads to a file: the drive takes
        // names that differ in case or in how accents are written for one.
        let taken = (!at_home && exists(&in_home)) || (!on_main && exists(&in_main));
        if taken {
            if !same_content(&in_main, &in_home, control).unwrap_or(false) {
                result.conflicting.push(relative.clone());
            }
            continue;
        }
        if here.weight(relative) || there.weight(relative) {
            if !on_main {
                link(&in_main, &in_home, main)?;
                result.home_written = true;
            } else if !at_home {
                result.added.push(relative.clone());
            } else {
                let now = SettledFile {
                    main: stamp(&in_main)?,
                    home: stamp(&in_home)?,
                };
                if settled.different.get(relative) == Some(&now) {
                    result.conflicting.push(relative.clone());
                } else if !compare_weights {
                    result.to_compare = true;
                } else if let Err(error) = super::filesystem::replaceable(&in_main) {
                    // On Windows a program has it open. It cannot become a
                    // link now, so reading it is of no use yet.
                    let refusal = super::filesystem::replace_blocked(relative, &error);
                    result.blocked.push((relative.clone(), refusal.reason));
                    result.to_compare = true;
                } else {
                    let (before, at_home) = (seen(&in_main), look(&in_home));
                    settled.different.remove(relative);
                    match shared_content(&in_main, &in_home, control)? {
                        Some((size, sha256)) => result.equal.push(EqualWeight {
                            file: ManifestFile {
                                relative: relative.clone(),
                                size,
                                sha256,
                                source: None,
                                copied_from: None,
                            },
                            before,
                            at_home,
                        }),
                        None => {
                            settled.different.insert(relative.clone(), now);
                            result.conflicting.push(relative.clone());
                        }
                    }
                }
            }
            continue;
        }
        // How a file looked before it was read, so that one that is written
        // meanwhile counts as written.
        let (main_then, home_then) = match (on_main, at_home) {
            (true, false) => {
                let now_main = stamp(&in_main)?;
                let copied = copy_file(main, home, relative, InPlaceOf::Nothing)?;
                result.home_written = true;
                (now_main, copied)
            }
            (false, true) => {
                let now_home = stamp(&in_home)?;
                let copied = copy_file(home, main, relative, InPlaceOf::Nothing)?;
                // An older copy of the drive does not have it.
                result.home_written = true;
                (copied, now_home)
            }
            _ => {
                let (now_main, now_home) = (stamp(&in_main)?, stamp(&in_home)?);
                let (main_written, home_written) =
                    settled.files.get(relative).map_or((true, true), |before| {
                        (before.main != now_main, before.home != now_home)
                    });
                if !main_written && !home_written && keep == Use::Written {
                    continue;
                }
                if !same_content(&in_main, &in_home, &small)? {
                    let take_main = keep == Use::Main || (main_written && !home_written);
                    let (from, to, lost) = if take_main {
                        (main, home, now_home)
                    } else {
                        (home, main, now_main)
                    };
                    if keep == Use::Main || (main_written && home_written) {
                        set_aside(to, relative, aside)?;
                    }
                    let copied = copy_file(from, to, relative, InPlaceOf::File(lost))?;
                    // Also when the home had the newer one: a copy of the
                    // drive from before has an older one.
                    result.home_written = true;
                    if take_main {
                        (now_main, copied)
                    } else {
                        (copied, now_home)
                    }
                } else {
                    // Perhaps copied by a run that stopped before it could say
                    // that it wrote to the home.
                    result.home_written |= home_written;
                    (now_main, now_home)
                }
            }
        };
        settled.files.insert(
            relative.clone(),
            SettledFile {
                main: main_then,
                home: home_then,
            },
        );
    }
    Ok(result)
}

/// A file of which `main` and `home` have two versions that both stay, so the
/// home cannot be given up: a weight, or a name that leads to another file.
pub(crate) fn two_versions(
    main: &Path,
    home: &Path,
    control: &CopyControl,
) -> Result<Option<PathBuf>> {
    let read =
        |dir: &Path| ModelFiles::read(dir).map_err(|error| PumasError::io_with_path(error, dir));
    let (here, there) = (read(main)?, read(home)?);
    let differ = |relative: &Path| {
        let (in_main, in_home) = (main.join(relative), home.join(relative));
        Ok::<_, PumasError>(
            exists(&in_main) && exists(&in_home) && !same_content(&in_main, &in_home, control)?,
        )
    };
    for (relative, weight) in &here.regular {
        if (*weight || !there.regular.contains_key(relative)) && differ(relative)? {
            return Ok(Some(relative.clone()));
        }
    }
    for relative in there.regular.keys() {
        let known = here.regular.contains_key(relative)
            || here.placed.contains_key(relative)
            || here.foreign.contains(relative);
        if !known && differ(relative)? {
            return Ok(Some(relative.clone()));
        }
    }
    Ok(None)
}

pub(crate) fn stamp(path: &Path) -> Result<Stamp> {
    std::fs::metadata(path)
        .map(|metadata| Stamp::of(&metadata))
        .map_err(|error| PumasError::io_with_path(error, path))
}

/// Point `link` at `target`, making the folders above it below `top`. A file
/// that came to be there stays.
fn link(link: &Path, target: &Path, top: &Path) -> Result<()> {
    if exists(link) && !std::fs::symlink_metadata(link).is_ok_and(|now| now.is_symlink()) {
        return Ok(());
    }
    if std::fs::read_link(link).is_ok_and(|now| super::placement::same_path(&now, target)) {
        return Ok(());
    }
    if let Some(parent) = link.parent().filter(|parent| *parent != top) {
        std::fs::create_dir_all(parent).map_err(|error| PumasError::io_with_path(error, parent))?;
    }
    replace_with_symlink(link, target, "home")
}

/// Copies that were not finished when Pumas was stopped.
fn remove_old_copies(dir: &Path) {
    for entry in walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if entry.file_type().is_file()
            && entry.file_name().to_string_lossy().starts_with(COPY_PREFIX)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Copy the small files of `main` into the folder `home`, which is not the
/// model's home yet, and compare them. Files that differ are copied again; one
/// that Pumas did not leave there like that is kept in `aside`, when given.
/// Weights are left alone.
pub(crate) fn complete(
    main: &Path,
    home: &Path,
    settled: &mut Settled,
    aside: Option<&Path>,
) -> Result<()> {
    remove_old_copies(home);
    let read =
        |dir: &Path| ModelFiles::read(dir).map_err(|error| PumasError::io_with_path(error, dir));
    let (files, there) = (read(main)?, read(home)?);
    for (relative, _) in files.regular.iter().filter(|(_, weight)| !**weight) {
        let (from, to) = (main.join(relative), home.join(relative));
        let from_then = stamp(&from)?;
        let to_then = if !exists(&to) {
            copy_file(main, home, relative, InPlaceOf::Nothing)?
        } else if !there.regular.contains_key(relative) {
            return Err(PumasError::Other(format!(
                "{} has the name of another file of the model there: the names differ only in \
                 case or in how accents are written, which that drive does not tell apart",
                relative.display()
            )));
        } else {
            let to_then = stamp(&to)?;
            if same_content(&from, &to, &CopyControl::default())? {
                to_then
            } else {
                if let Some(aside) = aside.filter(|_| !settled.left_at_home(relative, home)) {
                    set_aside(home, relative, aside)?;
                }
                copy_file(main, home, relative, InPlaceOf::File(to_then))?
            }
        };
        settled.files.insert(
            relative.clone(),
            SettledFile {
                main: from_then,
                home: to_then,
            },
        );
    }
    Ok(())
}

/// The home on the volume at `volume_root` that the links of `main` lead
/// into, when they lead into one.
pub(crate) fn home_of_links(main: &Path, volume_root: &Path) -> Option<String> {
    let files = ModelFiles::read(main).ok()?;
    files.placed.iter().find_map(|(relative, target)| {
        let PlacedCopy::Home(id) = target.copy(relative) else {
            return None;
        };
        super::placement::same_path(&target.volume_root, volume_root).then_some(id)
    })
}

/// The folders of `library` that hold a model, by model ID.
pub(crate) fn folders(library: &Path) -> std::io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut entries = walkdir::WalkDir::new(library)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'));
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(std::io::Error::other)?;
        if !entry.file_type().is_dir()
            || !(entry.path().join(super::journal::PAYLOAD_RECORD).is_file()
                || entry.path().join(METADATA).is_file())
        {
            continue;
        }
        if let Some(id) = model_id(library, entry.path()) {
            found.push(id);
        }
        // Files of those names further down are the model's own.
        entries.skip_current_dir();
    }
    Ok(found)
}

fn model_id(library: &Path, dir: &Path) -> Option<String> {
    let names: Option<Vec<&str>> = dir
        .strip_prefix(library)
        .ok()?
        .components()
        .map(|name| name.as_os_str().to_str())
        .collect();
    Some(names?.join("/"))
}

/// Make the folders above the home of `model_id`.
pub(crate) fn make_parents(volume_root: &Path, model_id: &str) -> Result<()> {
    let library = super::placement::volume_library(volume_root);
    let home = home_dir(volume_root, model_id);
    let Some(parent) = home.parent().filter(|parent| *parent != library) else {
        return Ok(());
    };
    if !library.is_dir() {
        return Err(PumasError::Other(format!(
            "{} is gone; its drive may have been disconnected",
            library.display()
        )));
    }
    require_real_folders(&library, parent.strip_prefix(&library).unwrap_or(parent))?;
    std::fs::create_dir_all(parent).map_err(|error| PumasError::io_with_path(error, parent))?;
    sync_up(parent, &library)
}

/// Remove the folders above the former home of `model_id` that are empty.
pub(crate) fn remove_empty_parents(volume_root: &Path, model_id: &str) {
    let library = super::placement::volume_library(volume_root);
    let home = home_dir(volume_root, model_id);
    for folder in home.ancestors().skip(1) {
        if folder == library
            || !folder.starts_with(&library)
            || std::fs::remove_dir(folder).is_err()
        {
            break;
        }
    }
}

/// Rename the folder `from` to `to` on one volume. An existing `to` stays.
pub(crate) fn rename_folder(from: &Path, to: &Path) -> Result<()> {
    rename_new(from, to).map_err(|error| PumasError::io_with_path(error, to))?;
    for parent in [to.parent(), from.parent()].into_iter().flatten() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Rename a file or folder to a name that is not taken.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    match crate::platform::filesystem::rename_directory_noreplace(from, to) {
        // The filesystem cannot check and rename in one step (FAT, some FUSE
        // drivers).
        Err(error)
            if exists(from)
                && !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::AlreadyExists
                        | std::io::ErrorKind::DirectoryNotEmpty
                        | std::io::ErrorKind::PermissionDenied
                        | std::io::ErrorKind::ReadOnlyFilesystem
                        | std::io::ErrorKind::StorageFull
                )
                && !exists(to) =>
        {
            std::fs::rename(from, to)
        }
        renamed => renamed,
    }
}
