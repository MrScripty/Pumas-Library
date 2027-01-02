//! Report and outcome types for library volumes. Fields and enum values are
//! only ever added. Refusals are decided from `code`, never from the wording
//! of `reason`, which is for people.

use serde::{Deserialize, Serialize};

/// Which of the library's drives a volume is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum LibraryVolumeKind {
    /// The drive holding the library root: every model's directory and
    /// records, and the library database.
    Primary,
    /// A registered drive that holds model files moved there.
    Additional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum LibraryVolumeState {
    Online,
    Offline,
}

/// Why a registered volume cannot be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum VolumeOfflineCode {
    /// The registered directory does not exist (drive missing or unmounted).
    RootMissing,
    /// The directory exists but holds a different filesystem, as when an
    /// unmounted mount point is left behind on the root filesystem.
    DifferentFilesystem,
    /// The directory is there but carries no volume marker.
    MarkerMissing,
    /// The marker names another volume.
    MarkerMismatch,
    /// The directory or its marker could not be read.
    Unreadable,
    /// The volume was adopted by a library at another path (a copy of this
    /// library, or this library before it moved). Registering the directory
    /// again adopts it here.
    LibraryMismatch,
}

/// What an offline volume means for a person: its drive is not there, or it
/// is there but cannot be used. Derived from [`VolumeOfflineCode`] by the
/// backend, so views never sort codes themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum VolumeOfflineCategory {
    /// The drive is unplugged or unmounted (its mount point may be left
    /// behind, empty or holding another filesystem).
    NotConnected,
    /// The drive is there, but Pumas cannot use it now (see the reason).
    Unusable,
}

impl VolumeOfflineCode {
    pub fn category(self) -> VolumeOfflineCategory {
        match self {
            Self::RootMissing | Self::DifferentFilesystem | Self::MarkerMissing => {
                VolumeOfflineCategory::NotConnected
            }
            Self::MarkerMismatch | Self::Unreadable | Self::LibraryMismatch => {
                VolumeOfflineCategory::Unusable
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LibraryVolume {
    pub volume_id: String,
    pub kind: LibraryVolumeKind,
    pub label: String,
    /// Where the volume is reached now (or was last registered).
    pub root: String,
    pub state: LibraryVolumeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_code: Option<VolumeOfflineCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_reason: Option<String>,
    /// Whether an offline volume is not connected or cannot be used now;
    /// present exactly when `offline_code` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_category: Option<VolumeOfflineCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_bytes: Option<u64>,
    /// Models with payload on this volume. For the primary volume: models
    /// whose payload is wholly local.
    pub model_count: u32,
    /// Recorded bytes of model files placed on this volume (additional
    /// volumes only).
    pub payload_bytes: u64,
    /// Why nothing about the models on this volume can be changed now,
    /// although it is online and they can be used. Absent when it can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_refused: Option<VolumeRefusal>,
    /// Models on this volume whose records and small files are not there
    /// yet, as v0.9.0 left them. Pumas completes them by itself. Absent when
    /// there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completing: Option<VolumeCompletion>,
}

/// How far the models of a v0.9.0 volume are completed (ADR 0019 §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct VolumeCompletion {
    /// Models completed since Pumas started.
    pub completed: u32,
    /// Models still to do, with the ones in `held_back`.
    pub remaining: u32,
    /// The model being completed now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// Models that cannot be completed now, and why. They work as before,
    /// and Pumas tries again by itself.
    pub held_back: Vec<HeldBackModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct HeldBackModel {
    pub model_id: String,
    pub code: VolumeRefusalCode,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ModelPlacementState {
    /// Every placed file resolves.
    Online,
    /// The volume is offline; the model is listed but cannot be used.
    Offline,
    /// A move of this model is running.
    Moving,
    /// A move stopped part way and waits for recovery (see `reason`).
    Interrupted,
}

/// A model whose payload is not wholly on the primary volume, or one on the
/// primary volume (`volume_id` is `primary`) that takes no change now: `online`
/// when its former copy on another volume is not removed yet, `interrupted`
/// when a move of it stopped while all its files were on the primary volume.
/// The other volume can hold a copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelPlacement {
    pub model_id: String,
    pub volume_id: String,
    pub state: ModelPlacementState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub placed_files: u32,
    pub payload_bytes: u64,
    /// Why the details of this model cannot be changed now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_refused: Option<VolumeRefusal>,
    /// Why it cannot be deleted now, as far as its volume decides. Deleting a
    /// model that is moving, or whose files another model uses, is refused too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_refused: Option<VolumeRefusal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ModelMoveDirection {
    /// From the primary volume to a registered volume.
    ToVolume,
    /// From a registered volume back to the primary volume.
    ToPrimary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ModelMovePhase {
    Copying,
    Verifying,
    Switching,
    Cleaning,
    Completed,
    Failed,
    Cancelled,
    /// Stopped part way (process exit or an offline volume); recovery
    /// finishes or undoes it when the volumes it needs are online.
    Interrupted,
}

impl ModelMovePhase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Why a volume operation was refused or a move failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum VolumeRefusalCode {
    NotFound,
    NotADirectory,
    SameVolumeAsPrimary,
    InsideLibrary,
    AlreadyRegistered,
    NotWritable,
    MarkerConflict,
    VolumeNotFound,
    VolumeOffline,
    VolumeInUse,
    ModelNotFound,
    NotMovable,
    HardLinks,
    SplitPlacement,
    AlreadyOnVolume,
    InsufficientSpace,
    MoveInProgress,
    ChangedDuringMove,
    VerificationFailed,
    CopyFailed,
    Cancelled,
    MoveNotFound,
    MoveFinished,
    /// A volume path must be absolute.
    NotAbsolute,
    /// The volume belongs to another library that cannot be checked now
    /// (its drive is away, or its records cannot be read). Registering again
    /// with `take_over` adopts it anyway.
    OwnerUnconfirmed,
    /// Symbolic links cannot be made on the library's drive pointing into
    /// the volume (on Windows: Developer Mode is off and Pumas lacks the
    /// symbolic-link privilege). Placed files are reached through them.
    SymlinksUnavailable,
    /// A file is larger than the volume's filesystem can hold (FAT32: 4 GiB
    /// less one byte). The reason names the files.
    FileTooLargeForVolume,
    /// The volume is reached over a network (NFS, SMB/CIFS and similar).
    /// A lost connection can hang every read of a placed file, so model
    /// files are not placed there.
    NetworkFilesystem,
    /// A model file is open in another program in a way that stops it being
    /// replaced (Windows). The reason names the file; nothing was changed.
    FileInUse,
    /// The volume holds other records than the ones this library knows, as
    /// after restoring an older copy of the drive. Nothing on it is changed
    /// until a person chooses with `choose_library_volume_records`.
    RecordsDiverged,
    /// The volume's own records cannot be read.
    RecordsUnreadable,
    /// Pumas has not read the volume's records yet. It does so by itself.
    RecordsNotRead,
    /// The folder a model would get on the volume already exists, or another
    /// model there uses the same files.
    ModelExistsOnVolume,
    /// A model file is not there, or has another size than recorded.
    FilesDiffer,
    /// The filesystem may lose a folder that is renamed while the drive is
    /// pulled out (FAT, exFAT, or one Pumas does not recognise).
    UnsafeRename,
    /// There is nothing to choose: the volume continues from the records
    /// this library knows.
    RecordsNotDiverged,
    /// A volume is open by itself, without the library it belongs to. What
    /// needs that library waits until it is open again.
    OpenAlone,
    /// Only a volume that is away can be forgotten, and this one is there.
    VolumeConnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct VolumeRefusal {
    pub code: VolumeRefusalCode,
    pub reason: String,
}

impl VolumeRefusal {
    pub(crate) fn into_error(self) -> crate::PumasError {
        crate::PumasError::VolumeRefused {
            code: self.code,
            reason: self.reason,
        }
    }

    pub fn new(code: VolumeRefusalCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelMoveStatus {
    pub move_id: String,
    pub model_id: String,
    /// The registered volume the move goes to or comes from.
    pub volume_id: String,
    pub direction: ModelMoveDirection,
    pub phase: ModelMovePhase,
    pub bytes_total: u64,
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<VolumeRefusalCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LibraryVolumesReport {
    pub contract_version: u32,
    pub volumes: Vec<LibraryVolume>,
    pub placements: Vec<ModelPlacement>,
    /// Running, interrupted, and this session's finished moves (latest per model).
    pub moves: Vec<ModelMoveStatus>,
    /// Conditions a person may want to act on: cleanup that waits for a
    /// volume, journals that cannot be read, and placed bytes nothing uses.
    #[serde(default)]
    pub issues: Vec<LibraryVolumeIssue>,
    /// Library drives Pumas found that this library does not use (ADR 0019
    /// §7). They are offered, never added.
    #[serde(default)]
    pub found: Vec<FoundVolume>,
    /// How far the search for library drives is.
    #[serde(default)]
    pub found_search: FoundVolumeSearch,
    /// Whether the top of the library's own drive is marked, so that another
    /// computer finds the library on it. Absent until it was looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_drive_marker: Option<MainDriveMarker>,
    /// The ID of the volume that is open by itself, without the library it
    /// belongs to (ADR 0019 §4). It is the only entry in `volumes` then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_alone: Option<String>,
    /// Models that cannot be moved or deleted, because an earlier change of
    /// them did not finish. `check_unfinished_change` looks whether it is over.
    /// Empty while a change or a download uses the library, since a change that
    /// runs cannot be told from one that stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unfinished_changes: Vec<UnfinishedChange>,
}

/// A model that a change which did not finish still holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UnfinishedChange {
    pub model_id: String,
    pub reason: String,
}

/// What `check_unfinished_change` found and did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum UnfinishedChangeOutcome {
    /// The model is whole in one place and nothing of it is left in the other.
    /// Both can be changed again.
    Released {
        model_ids: Vec<String>,
        /// What was found, for a person.
        found: String,
    },
    /// Nothing was changed. The reason says what was found.
    Kept { reason: String },
    /// No unfinished change holds the model.
    NoneLeft,
}

/// What a found folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum FoundVolumeKind {
    /// A library with its own database.
    Library,
    /// Model files placed there by a library on another drive (v0.9.0). The
    /// records of those models are with that library.
    PlacedFiles,
}

/// Whether a found drive can be opened, and why not. New codes may be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum FoundVolumeCode {
    /// It can be opened to look at.
    Ready,
    /// It is marked as a library drive, but holds no library and no models.
    Empty,
    /// The operating system could not read something on it.
    Unreadable,
    /// The marker is not one Pumas writes.
    MarkerDamaged,
    /// A record is larger than Pumas reads from a drive that was not added.
    TooLarge,
    /// A marker, folder or database is a symbolic link, which could lead
    /// outside the drive.
    UnsafeLink,
    /// A recorded path is not a plain path inside the drive.
    UnsafePath,
    /// The library the marker points to is not there.
    LibraryMissing,
    /// A newer Pumas wrote it.
    NewerVersion,
    /// The database has a table, view, trigger or index this Pumas does not
    /// know.
    UnknownSchema,
    DatabaseDamaged,
    /// The database was changed while it was read: another program uses it.
    InUse,
    /// The database was not closed cleanly, and this computer has no room
    /// for the private copy it must be read from.
    InsufficientSpace,
    /// Another connected drive has the same volume ID (a copy).
    DuplicateVolume,
    TimedOut,
    /// The drive or folder is no longer there.
    NotFound,
    /// This Pumas does not look for library drives.
    SearchOff,
}

/// The library a found drive belongs to, as its own records say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundVolumeOwner {
    /// Where that library was when it wrote the marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_root: Option<String>,
    /// That library's ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
    /// The owner is this library.
    pub this_library: bool,
}

/// A library drive Pumas found and does not use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundVolume {
    /// Names the offer in `open_found_library_volume` and
    /// `dismiss_found_library_volume`.
    pub found_id: String,
    pub label: String,
    /// The folder of the library, or of the placed files.
    pub root: String,
    /// Absent when it could not be found out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<FoundVolumeKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<FoundVolumeOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_count: Option<u32>,
    /// Bytes of model files on this drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_bytes: Option<u64>,
    /// Whether `open_found_library_volume` can show what is inside.
    pub can_open: bool,
    /// It is one volume of a library, with its own records in `root`.
    /// `register_library_volume` can add it to this library, and Pumas can
    /// open it by itself. Both look through the whole drive first and may
    /// still refuse it with a reason.
    #[serde(default)]
    pub is_volume: bool,
    pub code: FoundVolumeCode,
    /// What was found and, when it cannot be opened, why.
    pub reason: String,
    /// A person dismissed the offer. Views leave it out unless asked.
    pub dismissed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum FoundVolumeSearchState {
    /// This Pumas does not look for library drives.
    #[default]
    Off,
    /// Drives are being looked at; `found` holds what was found so far.
    Searching,
    Finished,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundVolumeSearch {
    pub state: FoundVolumeSearchState,
    /// When the last drive was looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Drives that were looked at.
    pub drives: u32,
    /// Drives that could not be looked at, or not to the end.
    #[serde(default)]
    pub not_checked: Vec<UncheckedDrive>,
    /// Why no drive could be looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UncheckedDrive {
    pub root: String,
    pub code: FoundVolumeCode,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum MainDriveMarkerState {
    /// The marker is there and points to this library.
    Marked,
    /// Pumas may not write at the top of the drive. The library works as
    /// before; only finding it on another computer needs its folder.
    NotWritable,
    /// The top of the drive holds another library's marker.
    OtherLibrary,
    /// The drive cannot be marked, for the reason given.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct MainDriveMarker {
    pub state: MainDriveMarkerState,
    /// The top of the drive holding the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum FoundModelFileState {
    /// It is there and, where a size is recorded, has it.
    Present,
    /// It is recorded but not there.
    Missing,
    /// It is there with another size than recorded.
    DifferentSize,
    /// It is on another drive of that library.
    OnAnotherDrive,
    /// It is a symbolic link, which Pumas does not follow here.
    LinkNotFollowed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundModelFile {
    /// Relative to the model's folder, with `/` between names.
    pub path: String,
    /// The size on this drive, or the recorded size of a missing file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub state: FoundModelFileState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundModel {
    pub model_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_type: Option<String>,
    pub files: Vec<FoundModelFile>,
    /// Bytes of its files on this drive.
    pub payload_bytes: u64,
}

/// A record left out of a found drive's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundLeftOut {
    pub name: String,
    pub code: FoundVolumeCode,
    pub reason: String,
}

/// What a found drive holds, read without changing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FoundVolumeContents {
    pub volume: FoundVolume,
    pub models: Vec<FoundModel>,
    /// Records that could not be used; the rest are in `models`.
    pub left_out: Vec<FoundLeftOut>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum OpenFoundVolumeOutcome {
    Opened {
        contents: Box<FoundVolumeContents>,
    },
    Refused {
        code: FoundVolumeCode,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum DismissFoundVolumeOutcome {
    /// `volume.dismissed` says how the offer stands now.
    Recorded { volume: FoundVolume },
    Refused {
        code: FoundVolumeCode,
        reason: String,
    },
}

/// What a [`LibraryVolumeIssue`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum LibraryVolumeIssueCode {
    /// Removing the placed bytes of a deleted or moved model waits for its
    /// volume to be connected.
    CleanupPending,
    /// A move journal could not be read; it is kept for a person to inspect.
    UnreadableJournal,
    /// A payload on an online volume that no model of this library links to.
    UnreferencedPayload,
    /// A staging directory on an online volume that no move owns.
    UnreferencedStaging,
    /// A model of this library is also on a volume. The one the library uses
    /// already stays in use; `bytes` is the size of the other.
    ModelOnTwoVolumes,
    /// A model is no longer on the volume that was its home.
    ModelGone,
    /// A file of a model on a volume is not there or has another size than
    /// recorded. The model is not used.
    FilesDiffer,
    /// A file of a model on a volume has another content than recorded.
    ContentDiffers,
    /// Files of a model that are not on its volume, so a volume opened alone
    /// lacks them.
    NotOnVolume,
    /// A model folder on a volume that is not used: its database does not
    /// list it, or it could not be added.
    UnlistedModel,
    /// The volume's records do not continue from the ones this library
    /// knows. A person chooses which to keep.
    RecordsDiverged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LibraryVolumeIssue {
    pub code: LibraryVolumeIssueCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// The file or directory concerned, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    pub reason: String,
}

// One is made for each request; a `Box` would change the type for callers.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum RegisterVolumeOutcome {
    Registered {
        volume: LibraryVolume,
    },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

/// Whether a volume can be opened by itself, without the library it belongs
/// to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum CheckVolumeOutcome {
    Ready {
        volume_id: String,
        label: String,
        /// The folder holding `.pumas-volume`, to start Pumas with.
        root: String,
    },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum UnregisterVolumeOutcome {
    Unregistered {
        volume_id: String,
    },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

/// A model that keeps files elsewhere when its volume is forgotten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct KeptModel {
    pub model_id: String,
    /// What it keeps, for people.
    pub reason: String,
}

/// The volume that is being forgotten, while a model that was only there is
/// deleted.
#[derive(Debug, Clone)]
pub(crate) struct ForgottenVolume {
    pub(crate) volume_id: String,
    /// The details of the model are saved here before it goes.
    pub(crate) saved: std::path::PathBuf,
}

/// Forgetting a volume that is not coming back (ADR 0019 §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ForgetVolumeOutcome {
    /// Nothing was changed. Ask the person, and call again with
    /// `confirmation` when they agree. It is good for what is listed here
    /// only: when that has changed since, the answer is this one again.
    NeedsConfirmation {
        volume_id: String,
        confirmation: String,
        /// What will happen, for people.
        warning: String,
        /// Models that are removed from the library: all their files are on
        /// the volume.
        removed: Vec<String>,
        /// Models that stay, with the files they have elsewhere.
        kept: Vec<KeptModel>,
    },
    Forgotten {
        volume_id: String,
        removed: Vec<String>,
        kept: Vec<KeptModel>,
        /// Where the records and small files of the removed models are kept.
        /// Absent when nothing was saved, now or by an earlier attempt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_to: Option<String>,
    },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

impl From<VolumeRefusal> for ForgetVolumeOutcome {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::Refused {
            code: refusal.code,
            reason: refusal.reason,
        }
    }
}

/// Whose records stay when a volume went another way than this library knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum VolumeRecordsChoice {
    /// The records on the volume replace the ones this library knows.
    Volume,
    /// The records this library knows replace the ones on the volume.
    /// Models that were deleted or renamed since the copy was made are listed
    /// again under their old IDs, because their files are on the volume.
    Library,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum VolumeRecordsOutcome {
    Chosen {
        volume_id: String,
    },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

impl From<VolumeRefusal> for VolumeRecordsOutcome {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::Refused {
            code: refusal.code,
            reason: refusal.reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ModelMoveOutcome {
    /// For `move_model_to_volume`: the move started. For `cancel_model_move`:
    /// cancellation was requested; `status` shows the move as it stands.
    Accepted { status: ModelMoveStatus },
    Refused {
        code: VolumeRefusalCode,
        reason: String,
    },
}

impl From<VolumeRefusal> for RegisterVolumeOutcome {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::Refused {
            code: refusal.code,
            reason: refusal.reason,
        }
    }
}

impl From<VolumeRefusal> for UnregisterVolumeOutcome {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::Refused {
            code: refusal.code,
            reason: refusal.reason,
        }
    }
}

impl From<VolumeRefusal> for ModelMoveOutcome {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::Refused {
            code: refusal.code,
            reason: refusal.reason,
        }
    }
}
