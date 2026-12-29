//! Look at a drive that was found, not added (ADR 0019 §7 and §8).
//!
//! Such a drive may come from anyone. Everything here only reads: no file on
//! the drive is created, changed or removed. Symbolic links are not
//! followed, sizes are checked before anything is read, and every recorded
//! path must be a plain path inside its folder. One bad model is left out
//! with a reason; the rest are still listed.

use super::journal::{PayloadManifest, MANIFEST_VERSION, PAYLOAD_RECORD};
use super::mounts::MountList;
use super::placement::{parse_placed_target, same_path, valid_payload_id};
use super::registry::{marker_path, VolumeMarker};
use super::types::{
    FoundLeftOut, FoundModel, FoundModelFile, FoundModelFileState, FoundVolumeCode,
    FoundVolumeKind, VolumeRefusal, VolumeRefusalCode,
};
use super::{INDEX_FILENAME, PAYLOADS_DIR, VOLUME_LIBRARY_DIR, VOLUME_STATE_DIR};
use crate::index::found_index::{
    read_found_index, FoundIndexAccess, FoundIndexError, FoundIndexProblem,
};
use crate::model_library::download_recovery::is_root_id_file;
use crate::platform::filesystem::open_real_file;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

/// Pumas's markers are a few hundred bytes.
pub(super) const MAX_MARKER_BYTES: u64 = 64 * 1024;
/// A payload record holds about 300 bytes for each file.
pub(crate) const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;
/// The largest other file that is read whole, of a model on a drive that is
/// added or opened. Tokenizers take tens of megabytes.
pub(crate) const MAX_READ_WHOLE_BYTES: u64 = 256 * 1024 * 1024;
/// Models and files listed for one drive, together. The app takes a reply of
/// a million JSON values, and a model is at most six of them, a file four.
const MAX_LISTED: usize = 100_000;
/// Text kept of one drive's models and files. Names may be 4 KiB each.
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// Marked folders offered from one drive.
const MAX_MARKED: usize = 256;
/// What is left out is named up to this number, and then counted.
const MAX_LEFT_OUT: usize = 1000;
/// Left free on this computer's drive beside a private copy, which holds
/// the library and other programs' files too.
const COPY_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// The longest path Pumas shows or follows.
const MAX_PATH_BYTES: usize = 4096;

/// Why something on a found drive cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LookRefusal {
    pub code: FoundVolumeCode,
    pub reason: String,
}

impl LookRefusal {
    pub(crate) fn new(code: FoundVolumeCode, reason: impl AsRef<str>) -> Self {
        Self {
            code,
            reason: shown(reason.as_ref()),
        }
    }

    fn unreadable(path: &Path, error: &std::io::Error) -> Self {
        Self::new(
            FoundVolumeCode::Unreadable,
            format!("{} cannot be read: {error}", path.display()),
        )
    }
}

impl From<FoundIndexError> for LookRefusal {
    fn from(error: FoundIndexError) -> Self {
        let code = match error.problem {
            FoundIndexProblem::NewerVersion => FoundVolumeCode::NewerVersion,
            FoundIndexProblem::UnknownSchema => FoundVolumeCode::UnknownSchema,
            FoundIndexProblem::Damaged => FoundVolumeCode::DatabaseDamaged,
            FoundIndexProblem::Unreadable => FoundVolumeCode::Unreadable,
            FoundIndexProblem::TooLarge => FoundVolumeCode::TooLarge,
            FoundIndexProblem::TimedOut => FoundVolumeCode::TimedOut,
        };
        Self::new(code, error.reason)
    }
}

type Looked<T> = std::result::Result<T, LookRefusal>;

/// When to give up on a slow drive.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline(pub Instant);

impl Deadline {
    fn check(self) -> Looked<()> {
        if Instant::now() < self.0 {
            Ok(())
        } else {
            Err(LookRefusal::new(
                FoundVolumeCode::TimedOut,
                "the drive took too long to answer",
            ))
        }
    }
}

/// What the look at one drive needs to know.
pub(crate) struct Look<'a> {
    pub mounts: &'a MountList,
    /// Where a private copy of a database may be made, on this computer.
    pub scratch: &'a Path,
    /// A person asked to see what is inside. The search itself leaves out
    /// what can take long: it copies no database, and a library with too
    /// many files for its time limit is offered without their number.
    pub asked: bool,
    pub deadline: Deadline,
}

/// What a library or volume folder holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Contents {
    pub models: Vec<FoundModel>,
    pub left_out: Vec<FoundLeftOut>,
    /// How many more were left out than `left_out` names.
    more_left_out: usize,
    /// The models are listed only when a person asks ([`Look::asked`]).
    pub not_listed: bool,
    /// Set when only the numbers were kept ([`Self::summarise`]).
    summary: Option<Totals>,
    /// One limit for a drive's own library and the files placed on it.
    kept: Kept,
}

/// The numbers an offer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Totals {
    pub models: usize,
    pub left_out: usize,
    pub payload_bytes: u64,
}

impl Contents {
    fn not_listed() -> Self {
        Self {
            not_listed: true,
            ..Self::default()
        }
    }

    pub(crate) fn totals(&self) -> Totals {
        self.summary.unwrap_or_else(|| Totals {
            models: self.models.len(),
            left_out: self.left_out.len().min(MAX_LEFT_OUT) + self.more_left_out,
            payload_bytes: self
                .models
                .iter()
                .map(|model| model.payload_bytes)
                .fold(0, u64::saturating_add),
        })
    }

    /// Keep only the numbers. The rest is read again when a person looks
    /// inside.
    pub(crate) fn summarise(&mut self) {
        *self = Self {
            not_listed: self.not_listed,
            summary: Some(self.totals()),
            ..Self::default()
        };
    }
}

/// A folder and, on Unix, its device and inode, so that it is known again
/// under another path without touching the drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub path: PathBuf,
    identity: Option<(u64, u64)>,
}

impl Place {
    pub(crate) fn of(path: &Path) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(path)
                .ok()
                .map(|found| (found.dev(), found.ino()))
        };
        #[cfg(not(unix))]
        let identity = None;
        Self {
            path: path.to_path_buf(),
            identity,
        }
    }

    pub(crate) fn is(&self, other: &Self) -> bool {
        same_path(&self.path, &other.path)
            || (self.identity.is_some() && self.identity == other.identity)
    }
}

/// A marked folder on a drive, and what is behind the marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sighting {
    /// The folder holding `.pumas-volume`.
    pub marked: Place,
    /// The folder of the library, or the volume with placed files.
    pub root: Place,
    pub marker: Option<VolumeMarker>,
    pub kind: Option<FoundVolumeKind>,
    /// The library's own ID, when the folder holds a library.
    pub library_id: Option<String>,
    pub contents: Looked<Contents>,
}

/// What looking at a whole drive gave.
#[derive(Debug, Default)]
pub(crate) struct DriveLook {
    pub sightings: Vec<Sighting>,
    /// Why the drive was not looked at to the end.
    pub problem: Option<LookRefusal>,
}

impl Look<'_> {
    /// Look for marked folders at the top of the drive at `top` and in the
    /// folders directly inside it, and no deeper. Other mounts below it are
    /// told by their path alone and not touched.
    pub(crate) fn at_drive(&self, top: &Path) -> DriveLook {
        let mut look = DriveLook::default();
        // The search keeps only the numbers; a person who looks inside gets
        // the rest from a new look.
        let kept = |mut sighting: Sighting| {
            if let (Ok(contents), false) = (&mut sighting.contents, self.asked) {
                contents.summarise();
            }
            sighting
        };
        look.sightings.extend(self.at_folder(top).map(kept));
        let entries = match std::fs::read_dir(top) {
            Ok(entries) => entries,
            // Another user's drive, or a system one: nothing to offer.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return look,
            Err(error) => {
                look.problem = Some(LookRefusal::unreadable(top, &error));
                return look;
            }
        };
        let mut folders = Vec::new();
        let mut names = Kept::default();
        for entry in entries {
            if let Err(refusal) = self.deadline.check() {
                look.problem = Some(refusal);
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    look.problem = Some(LookRefusal::unreadable(top, &error));
                    break;
                }
            };
            let path = entry.path();
            if entry.file_name() == VOLUME_STATE_DIR || self.mounts.is_mount_point(&path) {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if let Err(refusal) = names.file(&entry.file_name().to_string_lossy()) {
                    look.problem = Some(refusal);
                    break;
                }
                folders.push(path);
            }
        }
        folders.sort();
        for folder in folders {
            if let Err(refusal) = self.deadline.check() {
                look.problem.get_or_insert(refusal);
                break;
            }
            let Some(sighting) = self.at_folder(&folder) else {
                continue;
            };
            if look.sightings.len() == MAX_MARKED {
                look.problem.get_or_insert(LookRefusal::new(
                    FoundVolumeCode::TooLarge,
                    format!(
                        "{} has more than {MAX_MARKED} folders marked for Pumas. The rest are not \
                         shown",
                        top.display()
                    ),
                ));
                break;
            }
            look.sightings.push(kept(sighting));
        }
        look
    }

    /// What the marker in `folder` leads to; `None` without a marker, or
    /// when this user may not see it.
    pub(crate) fn at_folder(&self, folder: &Path) -> Option<Sighting> {
        let refused = |refusal| {
            Some(Sighting {
                marked: Place::of(folder),
                root: Place::of(folder),
                marker: None,
                kind: None,
                library_id: None,
                contents: Err(refusal),
            })
        };
        let state = folder.join(VOLUME_STATE_DIR);
        if self.mounts.is_mount_point(&state) {
            return refused(on_another_drive(&state));
        }
        match std::fs::symlink_metadata(&state) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(metadata) if metadata.is_symlink() => return refused(link_refusal(&state)),
            Ok(_) => return None,
            Err(error) => {
                return match error.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => None,
                    _ => refused(LookRefusal::unreadable(&state, &error)),
                }
            }
        }
        let path = marker_path(folder);
        let bytes = match read_small_file(&path, MAX_MARKER_BYTES) {
            // Alone and empty: a Pumas is about to put its marker there, or
            // was interrupted. There is nothing to offer.
            Ok(Some(bytes)) if bytes.is_empty() && holds_no_files(&state) => return None,
            Ok(Some(bytes)) => bytes,
            Ok(None) => return None,
            Err(refusal) => return refused(refusal),
        };
        let marker = match serde_json::from_slice::<VolumeMarker>(&bytes) {
            // Pumas names every volume by a UUID.
            Ok(marker) if uuid::Uuid::parse_str(&marker.volume_id).is_ok() => marker,
            Ok(_) => {
                return refused(LookRefusal::new(
                    FoundVolumeCode::MarkerDamaged,
                    format!("{} names no valid volume ID", path.display()),
                ))
            }
            Err(error) => {
                return refused(LookRefusal::new(
                    FoundVolumeCode::MarkerDamaged,
                    format!("{} is not a marker Pumas writes: {error}", path.display()),
                ))
            }
        };
        let mut sighting = Sighting {
            marked: Place::of(folder),
            root: Place::of(folder),
            marker: Some(marker.clone()),
            kind: None,
            library_id: None,
            contents: Ok(Contents::default()),
        };
        sighting.contents = self.behind_marker(&marker, &mut sighting);
        Some(sighting)
    }

    /// Follow the marker's path, if it has one, and read what is there.
    fn behind_marker(&self, marker: &VolumeMarker, sighting: &mut Sighting) -> Looked<Contents> {
        if let Some(path) = &marker.library_path {
            sighting.root = Place::of(&self.folder_inside(&sighting.marked.path, path)?);
            if present(&sighting.root.path.join(INDEX_FILENAME))? {
                return self.library(&sighting.root.path.clone(), sighting);
            }
        }
        // A volume: its own library (from v0.10.0), files a library on
        // another drive placed there (v0.9.0), or both while it is migrated.
        let mut library = None;
        let mut payloads = None;
        if let Some(state) = self.step(&sighting.root.path, VOLUME_STATE_DIR)? {
            library = self.step(&state, VOLUME_LIBRARY_DIR)?;
            payloads = self.step(&state, PAYLOADS_DIR)?;
        }
        let mut contents = Contents::default();
        let mut own_library = false;
        if let Some(library) = library {
            if present(&library.join(INDEX_FILENAME))? {
                own_library = true;
                contents = self.library(&library, sighting)?;
            }
        }
        if let Some(payloads) = payloads {
            self.placed_files(&payloads, &marker.volume_id, &mut contents)?;
            sighting.kind.get_or_insert(FoundVolumeKind::PlacedFiles);
        }
        if sighting.kind.is_none() && marker.library_path.is_some() {
            return Err(LookRefusal::new(
                FoundVolumeCode::LibraryMissing,
                format!(
                    "the marker on this drive points to a Pumas library in {}, but there is none",
                    sighting.root.path.display()
                ),
            ));
        }
        if !own_library && contents.models.is_empty() && contents.left_out.is_empty() {
            return Err(LookRefusal::new(
                FoundVolumeCode::Empty,
                "this folder is marked for a Pumas library, but holds no model files",
            ));
        }
        Ok(contents)
    }

    /// The folder `path` names below `top`: a plain relative path whose
    /// every step is a real folder on the same filesystem.
    fn folder_inside(&self, top: &Path, path: &str) -> Looked<PathBuf> {
        if path == "." {
            return Ok(top.to_path_buf());
        }
        let steps = plain_path(path).map_err(|why| {
            LookRefusal::new(
                FoundVolumeCode::UnsafePath,
                format!("the marker on this drive names a folder Pumas does not follow: {why}"),
            )
        })?;
        let mut folder = top.to_path_buf();
        for step in steps {
            folder = self.step(&folder, step)?.ok_or_else(|| {
                LookRefusal::new(
                    FoundVolumeCode::LibraryMissing,
                    format!(
                        "the marker on this drive points to a Pumas library in {}, which is not \
                         there",
                        folder.join(step).display()
                    ),
                )
            })?;
        }
        Ok(folder)
    }

    /// The folder `name` in `parent`; `None` when there is none. A link and
    /// the start of another drive are refused, so reading never leaves the
    /// drive. Every folder on the way to a file is entered through this.
    fn step(&self, parent: &Path, name: &str) -> Looked<Option<PathBuf>> {
        let folder = parent.join(name);
        // Told from the mount list first: a share must not be touched.
        if self.mounts.is_mount_point(&folder) {
            return Err(on_another_drive(&folder));
        }
        if !real_folder(&folder)? {
            return Ok(None);
        }
        // Mounted since the list was read.
        if !same_device(parent, &folder) {
            return Err(on_another_drive(&folder));
        }
        Ok(Some(folder))
    }

    /// The models of the library in `root`, from its index and folders.
    fn library(&self, root: &Path, sighting: &mut Sighting) -> Looked<Contents> {
        sighting.kind = Some(FoundVolumeKind::Library);
        sighting.library_id =
            crate::model_library::library_id_at(root).map(|library_id| library_id.to_string());
        match self.library_models(root) {
            Err(refusal) if refusal.code == FoundVolumeCode::TimedOut && !self.asked => {
                Ok(Contents::not_listed())
            }
            looked => looked,
        }
    }

    fn library_models(&self, root: &Path) -> Looked<Contents> {
        let Some(rows) = self.index(root)? else {
            return Ok(Contents::not_listed());
        };
        let mut contents = Contents::default();
        for row in rows {
            self.deadline.check()?;
            let model = match row {
                Ok(model) => model,
                Err(reason) => {
                    contents.leave_out(
                        "a model without a usable ID",
                        LookRefusal::new(FoundVolumeCode::DatabaseDamaged, reason),
                    );
                    continue;
                }
            };
            match self.model_files(root, &model.id, &mut contents.kept) {
                Ok(listed) => contents.models.push(found_model(
                    &model.id,
                    model.official_name.as_deref(),
                    model.model_type.as_deref(),
                    listed,
                )),
                Err(refusal) if stops_the_look(&refusal) => return Err(refusal),
                Err(refusal) => contents.leave_out(&model.id, refusal),
            }
        }
        Ok(contents)
    }

    /// Read the index in place, or from a private copy when it was left with
    /// a journal, which SQLite can only apply by writing. `None` when that
    /// waits until a person asks.
    fn index(&self, root: &Path) -> Looked<Option<IndexRows>> {
        let index = root.join(INDEX_FILENAME);
        let read = |path: &Path, access| {
            read_found_index(path, access, self.deadline.0).map_err(LookRefusal::from)
        };
        if file_length(&index)?.unwrap_or_default() == 0 {
            return Err(LookRefusal::new(
                FoundVolumeCode::DatabaseDamaged,
                "the library database is empty",
            ));
        }
        let beside = |suffix: &str| root.join(format!("{INDEX_FILENAME}{suffix}"));
        let left_over = || -> Looked<Vec<&str>> {
            let mut left_over = Vec::new();
            for suffix in ["-wal", "-journal"] {
                if file_length(&beside(suffix))?.unwrap_or_default() > 0 {
                    left_over.push(suffix);
                }
            }
            Ok(left_over)
        };
        let journals = left_over()?;
        if journals.is_empty() {
            let before = file_state(&index)?;
            let rows = read(&index, FoundIndexAccess::InPlace);
            // SQLite was told that nothing changes the file. If something
            // did, whatever was read, or found damaged, says nothing.
            if file_state(&index)? != before || !left_over()?.is_empty() {
                return Err(in_use());
            }
            return rows.map(Some);
        }
        if !self.asked {
            return Ok(None);
        }
        if journals.contains(&"-journal") {
            refuse_shared_journal(&beside("-journal"))?;
        }
        let copy = self.private_copy(root, &journals)?;
        let rows = read(
            &copy.path().join(INDEX_FILENAME),
            FoundIndexAccess::PrivateCopy,
        );
        // Removed now, not at the end of a longer look.
        drop(copy);
        rows.map(Some)
    }

    /// Copy the index and its journals to this computer. Refused when they
    /// change meanwhile: another program is using the library.
    fn private_copy(&self, root: &Path, suffixes: &[&str]) -> Looked<tempfile::TempDir> {
        let names: Vec<String> = std::iter::once("")
            .chain(suffixes.iter().copied())
            .map(|suffix| format!("{INDEX_FILENAME}{suffix}"))
            .collect();
        let state = || -> Looked<Vec<_>> {
            names
                .iter()
                .map(|name| file_state(&root.join(name)))
                .collect()
        };
        let before = state()?;
        let needed = before
            .iter()
            .fold(0_u64, |total, (length, _)| total.saturating_add(*length));
        let here = |error: std::io::Error| {
            LookRefusal::new(
                FoundVolumeCode::InsufficientSpace,
                format!("the library database could not be copied to this computer: {error}"),
            )
        };
        // Applying the journal can add as much again as the journal holds.
        let needed = needed.saturating_mul(2).saturating_add(COPY_RESERVE_BYTES);
        std::fs::create_dir_all(self.scratch).map_err(here)?;
        let available = fs2::available_space(self.scratch).map_err(here)?;
        if needed > available {
            return Err(LookRefusal::new(
                FoundVolumeCode::InsufficientSpace,
                format!(
                    "the library was not closed cleanly, so its database must be copied to this \
                     computer to read it. That needs {} free, and {} is",
                    super::bytes_text(needed),
                    super::bytes_text(available)
                ),
            ));
        }
        let copy = tempfile::Builder::new()
            .prefix(PRIVATE_COPY_PREFIX)
            .tempdir_in(self.scratch)
            .map_err(here)?;
        for name in &names {
            self.copy_file(&root.join(name), &copy.path().join(name), here)?;
        }
        if state()? != before {
            return Err(in_use());
        }
        Ok(copy)
    }

    fn copy_file(
        &self,
        from: &Path,
        to: &Path,
        here: impl Fn(std::io::Error) -> LookRefusal,
    ) -> Looked<()> {
        use std::io::Write;
        let there = |error: std::io::Error| LookRefusal::unreadable(from, &error);
        let mut source = open_real_file(from).map_err(there)?;
        let mut target = std::fs::File::create_new(to).map_err(&here)?;
        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            self.deadline.check()?;
            let read = source.read(&mut buffer).map_err(there)?;
            if read == 0 {
                return Ok(());
            }
            target.write_all(&buffer[..read]).map_err(&here)?;
        }
    }

    /// The files in a model's folder. A folder that is not there has none.
    fn model_files(
        &self,
        library: &Path,
        model_id: &str,
        kept: &mut Kept,
    ) -> Looked<Vec<FoundModelFile>> {
        let steps = plain_path(model_id).map_err(|why| {
            LookRefusal::new(
                FoundVolumeCode::UnsafePath,
                format!("its ID is not a plain path: {why}"),
            )
        })?;
        kept.model(model_id)?;
        let mut folder = library.to_path_buf();
        for step in steps {
            folder.push(step);
            if self.mounts.is_mount_point(&folder) || !real_folder(&folder)? {
                return Ok(Vec::new());
            }
        }
        let mut files = Vec::new();
        let walk = walkdir::WalkDir::new(&folder)
            .min_depth(1)
            .follow_links(false)
            .same_file_system(true)
            // Not sorted here: that reads a whole folder before the first
            // limit is checked.
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.')
                    && !self.mounts.is_mount_point(entry.path())
            });
        for entry in walk {
            self.deadline.check()?;
            let entry = entry.map_err(|error| {
                LookRefusal::new(
                    FoundVolumeCode::Unreadable,
                    format!("its folder cannot be read: {error}"),
                )
            })?;
            let kind = entry.file_type();
            let (size_bytes, state) = if kind.is_file() {
                let size = entry.metadata().ok().map(|metadata| metadata.len());
                (size, FoundModelFileState::Present)
            } else if kind.is_symlink() {
                let elsewhere = std::fs::read_link(entry.path())
                    .is_ok_and(|target| leads_to_another_volume(&target));
                let state = if elsewhere {
                    FoundModelFileState::OnAnotherDrive
                } else {
                    FoundModelFileState::LinkNotFollowed
                };
                (None, state)
            } else {
                continue;
            };
            let path = shown_path(entry.path().strip_prefix(&folder).unwrap_or(entry.path()));
            kept.file(&path)?;
            files.push(FoundModelFile {
                path,
                size_bytes,
                state,
            });
        }
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(files)
    }

    /// The models a v0.9.0 volume holds files of, from the record in each
    /// payload folder.
    fn placed_files(
        &self,
        payloads: &Path,
        volume_id: &str,
        contents: &mut Contents,
    ) -> Looked<()> {
        let unreadable = |error: std::io::Error| LookRefusal::unreadable(payloads, &error);
        let mut folders = Vec::new();
        let mut kept = Kept::default();
        for entry in std::fs::read_dir(payloads).map_err(unreadable)? {
            self.deadline.check()?;
            let entry = entry.map_err(unreadable)?;
            if is_root_id_file(&entry) {
                continue;
            }
            kept.file(&entry.file_name().to_string_lossy())?;
            folders.push(entry.path());
        }
        folders.sort();
        let recorded: HashSet<String> = contents
            .models
            .iter()
            .map(|model| model.model_id.clone())
            .collect();
        let mut listed = recorded.clone();
        for folder in folders {
            self.deadline.check()?;
            let name = folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            match self.payload(payloads, &name, volume_id, &mut contents.kept) {
                Ok(model) if listed.insert(model.model_id.clone()) => contents.models.push(model),
                Ok(model) if recorded.contains(&model.model_id) => contents.leave_out(
                    &name,
                    LookRefusal::new(
                        FoundVolumeCode::MarkerDamaged,
                        format!(
                            "the library it belongs to has not finished giving {} its folder \
                             here. Open that library once while the drive is connected",
                            model.model_id
                        ),
                    ),
                ),
                Ok(model) => contents.leave_out(
                    &name,
                    LookRefusal::new(
                        FoundVolumeCode::MarkerDamaged,
                        format!(
                            "it holds files of {}, which is already listed",
                            model.model_id
                        ),
                    ),
                ),
                Err(refusal) if stops_the_look(&refusal) => return Err(refusal),
                Err(refusal) => contents.leave_out(&name, refusal),
            }
        }
        contents
            .models
            .sort_by(|left, right| left.model_id.cmp(&right.model_id));
        Ok(())
    }

    fn payload(
        &self,
        payloads: &Path,
        name: &str,
        volume_id: &str,
        kept: &mut Kept,
    ) -> Looked<FoundModel> {
        let damaged = |reason: String| LookRefusal::new(FoundVolumeCode::MarkerDamaged, reason);
        let folder = if valid_payload_id(name) {
            self.step(payloads, name)?
        } else {
            None
        };
        let folder = folder.ok_or_else(|| damaged("it is not a folder Pumas makes".into()))?;
        let record = folder.join(PAYLOAD_RECORD);
        let bytes = read_small_file(&record, MAX_RECORD_BYTES)?.ok_or_else(|| {
            // The record is written last.
            LookRefusal::new(
                FoundVolumeCode::Empty,
                "a download or a copy to it is not finished",
            )
        })?;
        let manifest: PayloadManifest = serde_json::from_slice(&bytes)
            .map_err(|error| damaged(format!("its record cannot be read: {error}")))?;
        if manifest.version > MANIFEST_VERSION {
            return Err(LookRefusal::new(
                FoundVolumeCode::NewerVersion,
                "a newer Pumas wrote its record",
            ));
        }
        if manifest.payload_id != name || manifest.volume_id != volume_id {
            return Err(damaged("its record belongs to another folder".into()));
        }
        let unsafe_path = |what: &str, why: String| {
            LookRefusal::new(
                FoundVolumeCode::UnsafePath,
                format!("its record {what} that is not a plain path: {why}"),
            )
        };
        plain_path(&manifest.model_id).map_err(|why| unsafe_path("names a model", why))?;
        kept.model(&manifest.model_id)?;
        let mut files = Vec::new();
        for file in &manifest.files {
            self.deadline.check()?;
            // A drive written on Windows records `\` between names.
            let relative = file
                .relative
                .to_str()
                .map(|text| text.replace('\\', "/"))
                .ok_or_else(|| unsafe_path("names a file", "it is not valid Unicode".into()))?;
            let steps = plain_path(&relative).map_err(|why| unsafe_path("names a file", why))?;
            kept.file(&relative)?;
            let (size_bytes, state) = self.placed_file(&folder, &steps, file.size)?;
            files.push(FoundModelFile {
                path: shown(&relative),
                size_bytes: Some(size_bytes),
                state,
            });
        }
        Ok(found_model(&manifest.model_id, None, None, files))
    }

    /// The size and state of a file its record names, without following
    /// links or leaving the drive.
    fn placed_file(
        &self,
        folder: &Path,
        steps: &[&str],
        recorded: u64,
    ) -> Looked<(u64, FoundModelFileState)> {
        let mut path = folder.to_path_buf();
        for (position, step) in steps.iter().enumerate() {
            path.push(step);
            if self.mounts.is_mount_point(&path) {
                return Ok((recorded, FoundModelFileState::OnAnotherDrive));
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok((recorded, FoundModelFileState::Missing));
                }
                Err(error) => return Err(LookRefusal::unreadable(&path, &error)),
            };
            if metadata.is_symlink() {
                return Ok((recorded, FoundModelFileState::LinkNotFollowed));
            }
            if position + 1 < steps.len() {
                if !metadata.is_dir() {
                    return Ok((recorded, FoundModelFileState::Missing));
                }
            } else if !metadata.is_file() {
                return Ok((recorded, FoundModelFileState::Missing));
            } else if metadata.len() != recorded {
                return Ok((metadata.len(), FoundModelFileState::DifferentSize));
            }
        }
        Ok((recorded, FoundModelFileState::Present))
    }
}

/// Private copies of a found library's database, under the library's own
/// state directory. They live only while a drive is looked at.
pub(crate) const PRIVATE_COPY_PREFIX: &str = "look-";

impl Contents {
    fn leave_out(&mut self, name: &str, refusal: LookRefusal) {
        if self.left_out.len() >= MAX_LEFT_OUT {
            self.left_out.truncate(MAX_LEFT_OUT);
            self.more_left_out += 1;
            self.left_out.push(FoundLeftOut {
                name: format!("{} more", self.more_left_out),
                code: FoundVolumeCode::TooLarge,
                reason: format!("only the first {MAX_LEFT_OUT} are named"),
            });
            return;
        }
        self.left_out.push(FoundLeftOut {
            name: shown(name),
            code: refusal.code,
            reason: refusal.reason,
        });
    }
}

/// Why the volume in `root` cannot be locked alone. Another Pumas holds it,
/// and what it may be doing there is told.
pub(crate) fn drive_in_use(root: &Path, shown: &str) -> VolumeRefusal {
    let why = match unfinished_download(root) {
        Some(repo) => format!(
            "another Pumas is using {shown}. A download of {repo} to it is not finished: pause \
             that download there, or wait until it is finished, then try again"
        ),
        None => format!("another Pumas is using {shown}. Try again when it is closed"),
    };
    VolumeRefusal::new(VolumeRefusalCode::VolumeInUse, why)
}

/// What a download that is not finished on the volume in `root` brings, from
/// the note it keeps in its folder.
fn unfinished_download(root: &Path) -> Option<String> {
    let until = Instant::now() + std::time::Duration::from_secs(1);
    let payloads = root.join(VOLUME_STATE_DIR).join(PAYLOADS_DIR);
    if !std::fs::symlink_metadata(&payloads).ok()?.is_dir() {
        return None;
    }
    std::fs::read_dir(payloads)
        .ok()?
        .take_while(|_| Instant::now() < until)
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .find_map(|entry| {
            let note = entry.path().join(".pumas_download");
            let bytes = read_small_file(&note, MAX_RECORD_BYTES).ok()??;
            let note: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            Some(shown(note.get("repo_id")?.as_str()?))
        })
}

/// Refusals about the drive or its size end the look; the others are about
/// one model.
fn stops_the_look(refusal: &LookRefusal) -> bool {
    matches!(refusal.code, FoundVolumeCode::TimedOut)
        || (refusal.code == FoundVolumeCode::TooLarge && refusal.reason == TOO_MANY_FILES)
}

const TOO_MANY_FILES: &str = "it holds more models and files than Pumas lists for a found drive";

/// Whether a state folder certainly has neither a library nor placed files.
fn holds_no_files(state: &Path) -> bool {
    [VOLUME_LIBRARY_DIR, PAYLOADS_DIR].iter().all(|name| {
        std::fs::symlink_metadata(state.join(name))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// What one drive's list may take up in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Kept {
    listed: usize,
    text: usize,
}

impl Kept {
    fn model(&mut self, model_id: &str) -> Looked<()> {
        self.listed += 1;
        self.text(model_id)
    }

    fn file(&mut self, path: &str) -> Looked<()> {
        self.listed += 1;
        self.text(path)
    }

    fn text(&mut self, text: &str) -> Looked<()> {
        self.text = self.text.saturating_add(text.len());
        if self.listed > MAX_LISTED || self.text > MAX_TEXT_BYTES {
            return Err(LookRefusal::new(FoundVolumeCode::TooLarge, TOO_MANY_FILES));
        }
        Ok(())
    }
}

fn found_model(
    model_id: &str,
    name: Option<&str>,
    model_type: Option<&str>,
    files: Vec<FoundModelFile>,
) -> FoundModel {
    let last = model_id.rsplit('/').next().unwrap_or(model_id);
    FoundModel {
        model_id: shown(model_id),
        name: name
            .map(shown)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| shown(last)),
        model_type: model_type.map(shown).filter(|kind| !kind.is_empty()),
        payload_bytes: files
            .iter()
            .filter(|file| {
                matches!(
                    file.state,
                    FoundModelFileState::Present | FoundModelFileState::DifferentSize
                )
            })
            .filter_map(|file| file.size_bytes)
            .fold(0, u64::saturating_add),
        files,
    }
}

/// Whether a link in a model folder leads into a volume of that library: a
/// v0.9.0 payload, or a volume's own library. The path is not followed.
fn leads_to_another_volume(target: &Path) -> bool {
    parse_placed_target(target).is_some()
        || target
            .components()
            .zip(target.components().skip(1))
            .any(|(first, second)| {
                first.as_os_str() == VOLUME_STATE_DIR && second.as_os_str() == VOLUME_LIBRARY_DIR
            })
}

/// Where a file is that the records of the model in `model_dir` name. `None`
/// when the name leads out of the folder: the records may come with a drive
/// from anyone.
pub(crate) fn recorded_file(model_dir: &Path, name: &str) -> Option<PathBuf> {
    // Windows writes `\` between names.
    let steps = name.replace('\\', "/");
    let steps = plain_path(&steps).ok()?;
    Some(model_dir.join(steps.iter().collect::<PathBuf>()))
}

/// The steps of a plain relative path with `/` between names, or why it is
/// not one. The rule is the same on every platform, because a drive moves
/// between them.
pub(crate) fn plain_path(path: &str) -> std::result::Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("it is empty".into());
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("it is too long".into());
    }
    if path.chars().any(reordering_character) {
        return Err("it has control characters".into());
    }
    let steps: Vec<&str> = path.split('/').collect();
    for step in &steps {
        // `Component` finds drive letters and other prefixes on Windows.
        let mut parts = Path::new(step).components();
        let plain = matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        );
        if !plain || step.contains('\\') || (cfg!(windows) && step.contains(':')) {
            return Err(format!("\"{}\"", shown(path)));
        }
    }
    Ok(steps)
}

/// Controls, and the marks that change text direction: never in a path
/// Pumas writes.
fn reordering_character(character: char) -> bool {
    character.is_control()
        || matches!(character,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}')
}

/// Characters a person does not see. Some languages and emoji use the
/// joiners among them in ordinary names, so such a path is still followed.
fn unseen_character(character: char) -> bool {
    matches!(character,
        '\u{00ad}' | '\u{034f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200d}' | '\u{2028}' | '\u{2029}'
        | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
        | '\u{e0000}'..='\u{e0fff}')
}

/// Text from the drive as a person may be shown it. What they could not see
/// becomes a mark they can, so two different names never look the same for
/// it.
pub(crate) fn shown(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        let character = match character {
            '\n' | '\r' | '\t' => ' ',
            hidden if reordering_character(hidden) || unseen_character(hidden) => {
                char::REPLACEMENT_CHARACTER
            }
            plain => plain,
        };
        if out.len() + character.len_utf8() > MAX_PATH_BYTES {
            out.push('…');
            break;
        }
        out.push(character);
    }
    out
}

fn shown_path(path: &Path) -> String {
    let steps: Vec<String> = path
        .components()
        .map(|step| step.as_os_str().to_string_lossy().into_owned())
        .collect();
    shown(&steps.join("/"))
}

fn on_another_drive(path: &Path) -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::UnsafePath,
        format!(
            "{} is on another drive. Pumas reads only the drive it found",
            path.display()
        ),
    )
}

fn link_refusal(path: &Path) -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::UnsafeLink,
        format!(
            "{} is a symbolic link. Pumas does not follow links on a drive that was not added",
            path.display()
        ),
    )
}

/// Whether `path` is a folder itself. A link is refused; anything else is
/// not a folder.
fn real_folder(path: &Path) -> Looked<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => Err(link_refusal(path)),
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(LookRefusal::unreadable(path, &error)),
    }
}

fn present(path: &Path) -> Looked<bool> {
    Ok(file_length(path)?.is_some())
}

/// The length of the regular file at `path`; `None` when nothing is there.
fn file_length(path: &Path) -> Looked<Option<u64>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => Err(link_refusal(path)),
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.len())),
        Ok(_) => Err(LookRefusal::new(
            FoundVolumeCode::Unreadable,
            format!("{} is not a file", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(LookRefusal::unreadable(path, &error)),
    }
}

type IndexRows = Vec<std::result::Result<crate::index::found_index::FoundIndexModel, String>>;

/// What changes when a program writes to a file.
fn file_state(path: &Path) -> Looked<(u64, Option<std::time::SystemTime>)> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| LookRefusal::unreadable(path, &error))?;
    Ok((metadata.len(), metadata.modified().ok()))
}

fn in_use() -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::InUse,
        "another program is changing this library now. Try again when it is closed",
    )
}

/// A file of at most `limit` bytes; `None` when it is not there.
pub(crate) fn read_small_file(path: &Path, limit: u64) -> Looked<Option<Vec<u8>>> {
    let too_large = || {
        LookRefusal::new(
            FoundVolumeCode::TooLarge,
            format!(
                "{} is larger than any Pumas writes ({})",
                path.display(),
                super::bytes_text(limit)
            ),
        )
    };
    match file_length(path)? {
        None => return Ok(None),
        Some(length) if length > limit => return Err(too_large()),
        Some(_) => {}
    }
    let file = match open_real_file(path) {
        Ok(file) => file,
        // Another program moved it since.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(LookRefusal::unreadable(path, &error)),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| LookRefusal::unreadable(path, &error))?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(Some(bytes))
}

/// Refuse a rollback journal that names a journal shared with other
/// databases. Pumas never makes one, and SQLite would open, and could
/// delete, whatever file it names on this computer. The name is followed by
/// its length, a checksum and these 8 bytes at the end of the journal.
pub(crate) fn refuse_shared_journal(path: &Path) -> Looked<()> {
    use std::io::{Seek, SeekFrom};
    const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    let mut end = [0_u8; 8];
    let read = open_real_file(path).and_then(|mut file| {
        if file.metadata()?.len() < end.len() as u64 {
            return Ok(());
        }
        file.seek(SeekFrom::End(-(end.len() as i64)))?;
        file.read_exact(&mut end)
    });
    read.map_err(|error| LookRefusal::unreadable(path, &error))?;
    if end == MAGIC {
        return Err(LookRefusal::new(
            FoundVolumeCode::DatabaseDamaged,
            "the library database was left with a journal Pumas does not make",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn same_device(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::symlink_metadata(path).map(|metadata| metadata.dev());
    matches!((device(left), device(right)), (Ok(left), Ok(right)) if left == right)
}

/// Windows reaches another volume only through a mount point, which is a
/// link to `symlink_metadata` and refused before this.
#[cfg(not(unix))]
pub(super) fn same_device(_left: &Path, _right: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests;
