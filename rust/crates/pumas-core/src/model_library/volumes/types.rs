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

/// A model whose payload is not wholly on the primary volume.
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct VolumeRefusal {
    pub code: VolumeRefusalCode,
    pub reason: String,
}

impl VolumeRefusal {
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
