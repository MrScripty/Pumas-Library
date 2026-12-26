//! The search for library drives this library does not use (ADR 0019 §7).
//!
//! Every drive is looked at on a thread of its own. A drive that does not
//! answer keeps only that thread: the search reports it after the time
//! limit, goes on with the others, and starts no second look at it while the
//! first one hangs. The threads belong to no runtime, so neither startup nor
//! shutdown waits for a drive. They change nothing on the drives, except
//! that one writes the marker of the library's own drive; shutdown gives that
//! one a few seconds, so the marker is not left half written.
//!
//! The search runs at startup, on request, and for each drive that appears
//! in the mount list, which is read again every few seconds. Reading it asks
//! only the operating system, no drive.

use super::look::{Contents, Deadline, DriveLook, Look, LookRefusal, Place, Sighting};
use super::main_drive::mark_main_drive;
use super::mounts::{Mount, MountList, MountSource};
use super::placement::same_path;
use super::registry::{volume_label, DismissedOffer, RegisteredVolume, VolumeResolution};
use super::types::{
    FoundVolume, FoundVolumeCode, FoundVolumeKind, FoundVolumeOwner, FoundVolumeSearch,
    FoundVolumeSearchState, MainDriveMarker, UncheckedDrive,
};
use crate::platform::platform_display_path;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long one drive may take. A sleeping hard disk needs about ten seconds
/// to start turning.
const DRIVE_LIMIT: Duration = Duration::from_secs(30);
/// How long a person who asked to look inside waits for the drive at most.
const OPEN_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How often the mount list is read again.
const MOUNT_LIST_PERIOD: Duration = Duration::from_secs(5);
/// How long a shutdown waits for the marker of the library's own drive.
const MARK_GRACE: Duration = Duration::from_secs(5);

pub(crate) struct VolumeFinder {
    library_root: PathBuf,
    /// Where a private copy of a found database may be made.
    scratch: PathBuf,
    limit: Duration,
    state: Arc<Mutex<State>>,
    wake: Arc<tokio::sync::Notify>,
    /// Told when a drive came or left.
    changed: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct State {
    /// `None` until the search is started.
    source: Option<MountSource>,
    mounts: Arc<MountList>,
    /// How many searches were asked for, which of them the last reading of the
    /// mount list took up, and which one the last failed reading was for.
    asked: u64,
    taken: u64,
    failed: u64,
    list_error: Option<String>,
    drives: BTreeMap<Mount, DriveState>,
    next_look: u64,
    finished_at: Option<String>,
    main_drive_marker: Option<MainDriveMarker>,
    /// A thread is at the marker of the library's own drive. While it hangs
    /// no other is started.
    marking: bool,
}

#[derive(Default)]
struct DriveState {
    /// Looks at this drive that have not ended.
    running: HashMap<u64, Running>,
    /// Another look was asked for since the running ones started.
    again: bool,
    looked: bool,
    sightings: Vec<Arc<Sighting>>,
    problem: Option<LookRefusal>,
}

struct Running {
    /// How long it may take.
    until: Instant,
    /// Part of the search, not of opening one offer.
    search: bool,
}

impl DriveState {
    /// A look that is past its limit hangs in the operating system.
    fn hangs(&self) -> bool {
        let now = Instant::now();
        self.running.values().any(|look| now >= look.until)
    }

    fn searching(&self) -> bool {
        (self.again || self.running.values().any(|look| look.search)) && !self.hangs()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Ends a look in the shared state, also when its thread panics.
struct RunningLook {
    state: Arc<Mutex<State>>,
    drive: Mount,
    look: u64,
    until: Instant,
    wake: Arc<tokio::sync::Notify>,
}

impl Drop for RunningLook {
    fn drop(&mut self) {
        if let Some(drive) = lock(&self.state).drives.get_mut(&self.drive) {
            drive.running.remove(&self.look);
            if drive.again {
                self.wake.notify_one();
            }
        }
    }
}

/// Ends the marking in the shared state, also when its thread panics.
struct RunningMark(Arc<Mutex<State>>);

impl Drop for RunningMark {
    fn drop(&mut self) {
        lock(&self.0).marking = false;
    }
}

/// What the report needs of this library to tell its own drives from others.
pub(crate) struct OwnVolumes<'a> {
    pub library_root: &'a Path,
    pub library_id: Option<String>,
    pub registered: &'a [RegisteredVolume],
    pub resolutions: &'a [VolumeResolution],
    pub dismissed: &'a [DismissedOffer],
    /// Whether a marker is this library's.
    pub owns: &'a dyn Fn(&super::registry::VolumeMarker) -> bool,
}

impl VolumeFinder {
    pub(crate) fn new(
        library_root: &Path,
        scratch: PathBuf,
        changed: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            library_root: library_root.to_path_buf(),
            scratch,
            limit: DRIVE_LIMIT,
            state: Arc::default(),
            wake: Arc::default(),
            changed,
        }
    }

    /// Search now and keep up with the mount list until the task is dropped.
    pub(crate) async fn run(self: Arc<Self>, source: MountSource) {
        {
            let mut state = lock(&self.state);
            state.source = Some(source.clone());
            state.asked += 1;
        }
        self.remove_old_copies();
        let mut connected = None;
        loop {
            // One asked for from here on needs the next reading.
            let request = lock(&self.state).asked;
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let list = source.clone();
            // On its own thread: Windows asks its volume manager for the list.
            let spawned = std::thread::Builder::new()
                .name("pumas-mounts".into())
                .spawn(move || sender.send(list.list()).is_ok());
            match (spawned, receiver.await) {
                (Ok(_), Ok(Ok(mounts))) => {
                    let drives = Some(mounts.drives());
                    self.keep_up(mounts, request);
                    if drives != connected {
                        connected = drives;
                        self.changed.notify_one();
                    }
                }
                (Ok(_), Ok(Err(error))) => self.list_failed(&error.to_string(), request),
                (Ok(_), Err(_)) => self.list_failed("the reader stopped", request),
                (Err(error), _) => self.list_failed(&error.to_string(), request),
            }
            // Asked for a new search, or time to read the list again.
            let _ = tokio::time::timeout(MOUNT_LIST_PERIOD, self.wake.notified()).await;
        }
    }

    /// Copies a stopped process left behind.
    fn remove_old_copies(&self) {
        let Ok(entries) = std::fs::read_dir(&self.scratch) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name
                .to_string_lossy()
                .starts_with(super::look::PRIVATE_COPY_PREFIX)
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Look at every drive again. `false` when this Pumas does not search.
    pub(crate) fn search_again(&self) -> bool {
        {
            let mut state = lock(&self.state);
            if state.source.is_none() {
                return false;
            }
            state.asked += 1;
        }
        self.wake.notify_one();
        true
    }

    fn list_failed(&self, error: &str, request: u64) {
        let error = Some(format!("the mounted drives could not be listed: {error}"));
        let mut state = lock(&self.state);
        // Reported with its reason; the next reading still serves the request.
        state.failed = request;
        // It is tried again every few seconds; once in the log is enough.
        if state.list_error != error {
            tracing::warn!(error, "Library drives are not searched for");
            state.list_error = error;
        }
    }

    /// Take a new reading of the mount list: forget drives that left, look
    /// at the ones that came, and at all of them after a request.
    fn keep_up(&self, mounts: MountList, request: u64) {
        let mounts = Arc::new(mounts);
        let (due, mark) = self.take_reading(&mounts, request);
        for look in due {
            self.start_look(look, Arc::clone(&mounts));
        }
        if mark {
            self.start_marking(mounts);
        }
    }

    /// The looks that a new reading of the mount list asks for, and whether
    /// the library's own drive is to be marked. The looks count as running from
    /// here on, so no report calls the search finished before they start.
    fn take_reading(&self, mounts: &Arc<MountList>, request: u64) -> (Vec<RunningLook>, bool) {
        let drives = mounts.drives();
        let mut due = Vec::new();
        let mark;
        {
            let mut state = lock(&self.state);
            let all = request > state.taken;
            // Again on request: the person may have changed its permissions.
            mark = (all || state.main_drive_marker.is_none()) && !state.marking;
            state.marking |= mark;
            state.taken = request;
            state.list_error = None;
            state.mounts = Arc::clone(mounts);
            state.drives.retain(|drive, _| drives.contains(drive));
            for drive in drives {
                let known = state.drives.contains_key(&drive);
                let entry = state.drives.entry(drive.clone()).or_default();
                entry.again |= all || !known;
                if entry.again && entry.running.is_empty() {
                    entry.again = false;
                    let look = Running {
                        until: Instant::now() + self.limit,
                        search: true,
                    };
                    due.extend(self.begin_look(&mut state, &drive, look));
                }
            }
        }
        (due, mark)
    }

    fn begin_look(
        &self,
        state: &mut State,
        drive: &Mount,
        running: Running,
    ) -> Option<RunningLook> {
        state.next_look += 1;
        let look = state.next_look;
        let until = running.until;
        state.drives.get_mut(drive)?.running.insert(look, running);
        Some(RunningLook {
            state: Arc::clone(&self.state),
            drive: drive.clone(),
            look,
            until,
            wake: Arc::clone(&self.wake),
        })
    }

    fn start_look(&self, running: RunningLook, mounts: Arc<MountList>) {
        let drive = running.drive.clone();
        let scratch = self.scratch.clone();
        let deadline = Deadline(running.until);
        let spawned = std::thread::Builder::new()
            .name("pumas-find-drive".into())
            .spawn(move || {
                quiet_missing_media();
                let found = Look {
                    mounts: &mounts,
                    scratch: &scratch,
                    asked: false,
                    deadline,
                }
                .at_drive(&running.drive.point);
                record(&running, found);
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, drive = %drive.point.display(), "A drive could not be looked at");
            if let Some(looked) = lock(&self.state).drives.get_mut(&drive) {
                looked.problem = Some(unread(&error));
            }
        }
    }

    fn start_marking(&self, mounts: Arc<MountList>) {
        let marking = RunningMark(Arc::clone(&self.state));
        let library_root = self.library_root.clone();
        let spawned = std::thread::Builder::new()
            .name("pumas-mark-drive".into())
            .spawn(move || {
                let marker = mark_main_drive(&mounts, &library_root);
                tracing::debug!(?marker, "Looked at the marker of the library's own drive");
                lock(&marking.0).main_drive_marker = Some(marker);
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "The library's own drive could not be marked");
        }
    }

    /// Wait until no marker is being written. A drive that hangs is waited
    /// for no longer than [`MARK_GRACE`].
    pub(crate) async fn finish_marking(&self) {
        let until = Instant::now() + MARK_GRACE;
        while lock(&self.state).marking {
            if Instant::now() >= until {
                tracing::warn!("The marker of the library's own drive was not finished in time");
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The offers and the state of the search. Nothing here waits for a
    /// found drive.
    pub(crate) fn report(
        &self,
        own: &OwnVolumes<'_>,
    ) -> (Vec<FoundVolume>, FoundVolumeSearch, Option<MainDriveMarker>) {
        let (sightings, mounts, search, marker) = {
            let state = lock(&self.state);
            (
                state.sightings(),
                Arc::clone(&state.mounts),
                state.search(),
                state.main_drive_marker.clone(),
            )
        };
        let found = offers(&sightings, &mounts, own)
            .into_iter()
            .map(|(_, offer)| offer)
            .collect();
        (found, search, marker)
    }

    /// The offer `found_id`, and the folder it is about.
    pub(crate) fn offer(
        &self,
        found_id: &str,
        own: &OwnVolumes<'_>,
    ) -> Result<(FoundVolume, PathBuf), LookRefusal> {
        let (sightings, mounts) = {
            let state = lock(&self.state);
            if state.source.is_none() {
                return Err(search_off());
            }
            (state.sightings(), Arc::clone(&state.mounts))
        };
        offers(&sightings, &mounts, own)
            .into_iter()
            .find(|(_, offer)| offer.found_id == found_id)
            .map(|(sighting, offer)| (offer, sighting.marked.path.clone()))
            .ok_or_else(not_found)
    }

    /// Read the marked folder `marked` again, for a person to look at. The
    /// drive may have left or changed since the search.
    pub(crate) async fn read_again(&self, marked: &Path) -> Result<Sighting, LookRefusal> {
        let (drive, mounts) = {
            let state = lock(&self.state);
            let Some((drive, looked)) = state.drives.iter().find(|(_, looked)| {
                looked
                    .sightings
                    .iter()
                    .any(|sighting| sighting.marked.path == marked)
            }) else {
                return Err(not_found());
            };
            if looked.hangs() {
                return Err(timed_out(&drive.point));
            }
            (drive.clone(), Arc::clone(&state.mounts))
        };
        let until = Instant::now() + OPEN_LIMIT;
        let look = Running {
            until,
            search: false,
        };
        let running = self
            .begin_look(&mut lock(&self.state), &drive, look)
            .ok_or_else(not_found)?;
        let scratch = self.scratch.clone();
        let folder = marked.to_path_buf();
        let deadline = Deadline(until);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("pumas-open-drive".into())
            .spawn(move || {
                quiet_missing_media();
                let sighting = Look {
                    mounts: &mounts,
                    scratch: &scratch,
                    asked: true,
                    deadline,
                }
                .at_folder(&folder);
                record_one(&running, &folder, sighting.as_ref());
                drop(running);
                let _ = sender.send(sighting);
            })
            .map_err(|error| unread(&error))?;
        match tokio::time::timeout_at(until.into(), receiver).await {
            Err(_) => Err(timed_out(&drive.point)),
            Ok(Err(_)) => Err(LookRefusal::new(
                FoundVolumeCode::Unreadable,
                "reading the drive stopped unexpectedly",
            )),
            Ok(Ok(sighting)) => sighting.ok_or_else(not_found),
        }
    }
}

impl State {
    fn sightings(&self) -> Vec<Arc<Sighting>> {
        self.drives
            .values()
            .flat_map(|drive| drive.sightings.iter().cloned())
            .collect()
    }

    fn search(&self) -> FoundVolumeSearch {
        if self.source.is_none() {
            return FoundVolumeSearch {
                reason: Some(search_off().reason),
                ..FoundVolumeSearch::default()
            };
        }
        let searching = self.asked > self.taken.max(self.failed)
            || self.drives.values().any(DriveState::searching);
        let not_checked = self
            .drives
            .iter()
            .filter_map(|(drive, looked)| {
                let refusal = if looked.hangs() {
                    timed_out(&drive.point)
                } else {
                    looked.problem.clone()?
                };
                Some(UncheckedDrive {
                    root: platform_display_path(&drive.point),
                    code: refusal.code,
                    reason: refusal.reason,
                })
            })
            .collect();
        let drives = self.drives.values().filter(|drive| drive.looked).count();
        FoundVolumeSearch {
            state: if searching {
                FoundVolumeSearchState::Searching
            } else {
                FoundVolumeSearchState::Finished
            },
            finished_at: self.finished_at.clone(),
            drives: u32::try_from(drives).unwrap_or(u32::MAX),
            not_checked,
            reason: self.list_error.clone(),
        }
    }
}

/// Keep what a finished look found.
fn record(running: &RunningLook, found: DriveLook) {
    let mut state = lock(&running.state);
    state.finished_at = Some(chrono::Utc::now().to_rfc3339());
    let drive = state.drives.get_mut(&running.drive);
    // A look from before the drive left and came back does not count.
    if let Some(drive) = drive.filter(|drive| drive.running.contains_key(&running.look)) {
        drive.looked = true;
        drive.sightings = found.sightings.into_iter().map(Arc::new).collect();
        drive.problem = found.problem;
    }
}

/// Keep what a second look at one folder found, so its offer is up to date.
fn record_one(running: &RunningLook, marked: &Path, now: Option<&Sighting>) {
    let mut state = lock(&running.state);
    let drive = state.drives.get_mut(&running.drive);
    let Some(drive) = drive.filter(|drive| drive.running.contains_key(&running.look)) else {
        return;
    };
    drive
        .sightings
        .retain(|sighting| sighting.marked.path != marked);
    if let Some(now) = now {
        let mut now = now.clone();
        if let Ok(contents) = &mut now.contents {
            contents.summarise();
        }
        drive.sightings.push(Arc::new(now));
    }
}

fn volume_id(sighting: &Sighting) -> Option<&str> {
    sighting
        .marker
        .as_ref()
        .map(|marker| marker.volume_id.as_str())
}

/// The offers of a folder that was just read again. `None` when another
/// drive is there now.
pub(crate) fn opened(
    found_id: &str,
    sighting: Sighting,
    own: &OwnVolumes<'_>,
) -> Result<(FoundVolume, Contents), LookRefusal> {
    if self::found_id(&sighting) != found_id {
        return Err(LookRefusal::new(
            FoundVolumeCode::NotFound,
            "another drive is there now. Look for drives again",
        ));
    }
    let offer = offer(&sighting, None, own);
    sighting.contents.map(|contents| (offer, contents))
}

/// The sightings that are not this library's own drives, as offers. Of
/// several drives with one volume ID only the first can be opened.
fn offers<'a>(
    sightings: &'a [Arc<Sighting>],
    mounts: &MountList,
    own: &OwnVolumes<'_>,
) -> Vec<(&'a Sighting, FoundVolume)> {
    let mut sightings: Vec<&Sighting> = sightings.iter().map(Arc::as_ref).collect();
    sightings.sort_by(|left, right| left.marked.path.cmp(&right.marked.path));
    // Places in use, and offers made, by volume ID.
    let mut taken: HashMap<&str, Place> = HashMap::new();
    for (volume, resolution) in own.registered.iter().zip(own.resolutions) {
        if let Some(root) = resolution.online_root() {
            taken.insert(&volume.volume_id, Place::of(&mounts.as_searched(root)));
        }
    }
    let library = Place::of(&mounts.as_searched(own.library_root));
    let own_roots: Vec<(&str, PathBuf)> = own
        .registered
        .iter()
        .map(|volume| (volume.volume_id.as_str(), mounts.as_searched(&volume.root)))
        .collect();
    let mut places: Vec<&Place> = Vec::new();
    let mut offers = Vec::new();
    for sighting in sightings {
        let listed = own_roots.iter().any(|(id, root)| {
            Some(*id) == volume_id(sighting) && same_path(root, &sighting.marked.path)
        });
        let twin = volume_id(sighting).and_then(|id| taken.get(id)).cloned();
        let in_use = twin.as_ref().is_some_and(|twin| twin.is(&sighting.marked));
        // One folder can be reached through several mounts.
        let seen = places.iter().any(|place| place.is(&sighting.root));
        if listed || in_use || seen || library.is(&sighting.root) {
            continue;
        }
        places.push(&sighting.root);
        if let (Some(id), None) = (volume_id(sighting), &twin) {
            taken.insert(id, sighting.marked.clone());
        }
        let twin = twin.as_ref().map(|twin| twin.path.as_path());
        offers.push((sighting, offer(sighting, twin, own)));
    }
    offers
}

fn offer(sighting: &Sighting, twin: Option<&Path>, own: &OwnVolumes<'_>) -> FoundVolume {
    let refusal = match (&sighting.contents, twin) {
        (Err(refusal), _) => Some(refusal.clone()),
        (Ok(_), Some(twin)) => Some(LookRefusal::new(
            FoundVolumeCode::DuplicateVolume,
            format!(
                "it has the same volume ID as {}, so one is a copy of the other. Pumas uses only \
                 the first. Disconnect that one to open this one",
                platform_display_path(twin)
            ),
        )),
        (Ok(_), None) => None,
    };
    let contents = sighting
        .contents
        .as_ref()
        .ok()
        .filter(|contents| !contents.not_listed)
        .map(Contents::totals);
    let models = contents.map(|totals| totals.models);
    let left_out = contents.map_or(0, |totals| totals.left_out);
    let owner = sighting.marker.as_ref().map(|marker| FoundVolumeOwner {
        library_root: marker
            .library_root
            .as_deref()
            .map(|root| super::look::shown(&platform_display_path(root))),
        library_id: sighting
            .library_id
            .clone()
            .or_else(|| marker.set_id.as_deref().map(super::look::shown)),
        this_library: match (&sighting.library_id, &own.library_id) {
            // A folder with a library belongs to that library.
            (Some(there), Some(here)) => there == here,
            (Some(_), None) => false,
            (None, _) => marker.library_root.is_some() && (own.owns)(marker),
        },
    });
    let (code, reason) = match refusal {
        Some(refusal) => (refusal.code, refusal.reason),
        None => (
            FoundVolumeCode::Ready,
            description(sighting, owner.as_ref(), models, own) + &left_out_note(left_out),
        ),
    };
    FoundVolume {
        found_id: found_id(sighting),
        label: super::look::shown(&volume_label(None, &sighting.marked.path)),
        root: super::look::shown(&platform_display_path(&sighting.root.path)),
        kind: sighting.kind,
        volume_id: volume_id(sighting).map(str::to_string),
        owner,
        model_count: models.map(|models| u32::try_from(models).unwrap_or(u32::MAX)),
        payload_bytes: contents.map(|totals| totals.payload_bytes),
        can_open: code == FoundVolumeCode::Ready,
        is_volume: code == FoundVolumeCode::Ready && one_volume(sighting),
        code,
        reason,
        dismissed: own
            .dismissed
            .iter()
            .any(|offer| offer.covers(volume_id(sighting), &sighting.marked.path)),
    }
}

/// Whether it is one volume of a library, with its own records.
fn one_volume(sighting: &Sighting) -> bool {
    sighting.kind == Some(FoundVolumeKind::Library)
        && sighting
            .marker
            .as_ref()
            .is_some_and(|marker| marker.library_path.is_none())
}

/// What a drive that can be opened is, in one sentence.
fn description(
    sighting: &Sighting,
    owner: Option<&FoundVolumeOwner>,
    models: Option<usize>,
    own: &OwnVolumes<'_>,
) -> String {
    let models = match models {
        None => "models that are listed when you look inside".to_string(),
        Some(0) => "no models".to_string(),
        Some(1) => "1 model".to_string(),
        Some(many) => format!("{many} models"),
    };
    let this_library = owner.is_some_and(|owner| owner.this_library);
    match sighting.kind {
        Some(FoundVolumeKind::Library) if one_volume(sighting) => {
            let whose = if this_library { "this" } else { "a" };
            format!("One drive of {whose} Pumas library, with {models}")
        }
        Some(FoundVolumeKind::Library) if this_library => {
            format!("A copy of this library with {models}")
        }
        Some(FoundVolumeKind::Library) => format!("A Pumas library with {models}"),
        _ if this_library => {
            let expected = own
                .registered
                .iter()
                .find(|volume| Some(volume.volume_id.as_str()) == volume_id(sighting));
            match expected {
                Some(volume) => format!(
                    "Files of {models} this library placed there. It expects this drive at {}",
                    platform_display_path(&volume.root)
                ),
                None => format!(
                    "Files of {models} this library placed there. The drive is not in its list"
                ),
            }
        }
        _ => match owner.and_then(|owner| owner.library_root.as_deref()) {
            Some(library) => {
                format!("Files of {models} that belong to the Pumas library in {library}")
            }
            None => format!("Files of {models} that belong to another Pumas library"),
        },
    }
}

fn left_out_note(left_out: usize) -> String {
    match left_out {
        0 => String::new(),
        1 => ". 1 item cannot be used; look inside for the reason".into(),
        many => format!(". {many} items cannot be used; look inside for the reasons"),
    }
}

fn found_id(sighting: &Sighting) -> String {
    let mut hash = Sha256::new();
    hash.update(volume_id(sighting).unwrap_or_default());
    hash.update([0]);
    hash.update(sighting.marked.path.as_os_str().as_encoded_bytes());
    let mut id = hex::encode(hash.finalize());
    id.truncate(32);
    id
}

fn not_found() -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::NotFound,
        "this drive is not there any more. Look for drives again",
    )
}

fn search_off() -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::SearchOff,
        "this Pumas was started without the search for library drives",
    )
}

fn unread(error: &std::io::Error) -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::Unreadable,
        format!("the drive could not be read: {error}"),
    )
}

fn timed_out(point: &Path) -> LookRefusal {
    LookRefusal::new(
        FoundVolumeCode::TimedOut,
        format!(
            "{} does not answer. It may be asleep or failing",
            platform_display_path(point)
        ),
    )
}

/// Windows can show a "no disk in the drive" window for an empty card
/// reader; for this thread it answers with an error instead.
fn quiet_missing_media() {
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SetThreadErrorMode, SEM_FAILCRITICALERRORS,
        };
        // SAFETY: changes only this thread's error mode; a null previous mode
        // is allowed.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, std::ptr::null_mut()) };
    }
}

#[cfg(test)]
mod tests;
