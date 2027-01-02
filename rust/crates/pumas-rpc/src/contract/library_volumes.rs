//! Library volume methods (ADR 0013): register a directory on another
//! filesystem as a library volume, report where models' files are, and move
//! a model's files between volumes. Library drives found on this computer are
//! offered, looked into and dismissed (ADR 0019). Every method is additive. Refusals are in-band: `success: false`
//! with `result.outcome: "refused"`, a `code` to decide on and a `reason` to
//! show.

use pumas_library::model_library::{
    CheckVolumeOutcome, DismissFoundVolumeOutcome, ForgetVolumeOutcome, LibraryVolumesReport,
    ModelMoveOutcome, OpenFoundVolumeOutcome, RegisterVolumeOutcome, UnfinishedChangeOutcome,
    UnregisterVolumeOutcome, VolumeRecordsChoice, VolumeRecordsOutcome,
};
use serde::{Deserialize, Serialize};

/// `register_library_volume` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RegisterLibraryVolumeParams {
    /// A directory on another filesystem than the library.
    pub(crate) path: String,
    /// Shown instead of the directory name.
    #[serde(default)]
    pub(crate) label: Option<String>,
    /// Adopt a volume whose owning library cannot be checked (after an
    /// `owner_unconfirmed` refusal). A volume its owner still uses is never
    /// taken over.
    #[serde(default)]
    pub(crate) take_over: bool,
}

/// `check_library_volume` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckLibraryVolumeParams {
    /// The folder holding `.pumas-volume`.
    pub(crate) path: String,
}

/// `unregister_library_volume` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LibraryVolumeIdParams {
    pub(crate) volume_id: String,
}

/// `forget_library_volume` request. The first call has no `confirmation`: its
/// reply says what forgetting the volume does.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ForgetLibraryVolumeParams {
    pub(crate) volume_id: String,
    /// From the `needs_confirmation` reply a person agreed to.
    #[serde(default)]
    pub(crate) confirmation: Option<String>,
}

/// `move_model_to_volume` request. `volume_id: "primary"` moves the model's
/// files to the primary volume, which holds the library's records.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MoveModelToVolumeParams {
    pub(crate) model_id: String,
    pub(crate) volume_id: String,
}

/// `cancel_model_move` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CancelModelMoveParams {
    pub(crate) model_id: String,
}

/// `check_unfinished_change` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckUnfinishedChangeParams {
    /// A model of `unfinished_changes` in the volumes report.
    pub(crate) model_id: String,
}

/// `choose_library_volume_records` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ChooseLibraryVolumeRecordsParams {
    pub(crate) volume_id: String,
    /// The side whose records stay.
    pub(crate) keep: VolumeRecordsChoice,
}

/// `open_found_library_volume` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct OpenFoundLibraryVolumeParams {
    /// `found_id` of an entry of `found` in the volumes report.
    pub(crate) found_id: String,
}

/// `dismiss_found_library_volume` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DismissFoundLibraryVolumeParams {
    pub(crate) found_id: String,
    /// `false` offers the drive again.
    #[serde(default = "dismissed_by_default")]
    pub(crate) dismissed: bool,
}

fn dismissed_by_default() -> bool {
    true
}

/// `list_library_volumes` and `find_library_volumes` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LibraryVolumesOutcome {
    success: bool,
    report: LibraryVolumesReport,
}

impl LibraryVolumesOutcome {
    pub(crate) fn new(report: LibraryVolumesReport) -> Self {
        Self {
            success: true,
            report,
        }
    }
}

/// `register_library_volume` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RegisterLibraryVolumeOutcome {
    success: bool,
    result: RegisterVolumeOutcome,
}

impl RegisterLibraryVolumeOutcome {
    pub(crate) fn new(result: RegisterVolumeOutcome) -> Self {
        Self {
            success: matches!(result, RegisterVolumeOutcome::Registered { .. }),
            result,
        }
    }
}

/// `check_library_volume` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckLibraryVolumeOutcome {
    success: bool,
    result: CheckVolumeOutcome,
}

impl CheckLibraryVolumeOutcome {
    pub(crate) fn new(result: CheckVolumeOutcome) -> Self {
        Self {
            success: matches!(result, CheckVolumeOutcome::Ready { .. }),
            result,
        }
    }
}

/// `unregister_library_volume` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UnregisterLibraryVolumeOutcome {
    success: bool,
    result: UnregisterVolumeOutcome,
}

impl UnregisterLibraryVolumeOutcome {
    pub(crate) fn new(result: UnregisterVolumeOutcome) -> Self {
        Self {
            success: matches!(result, UnregisterVolumeOutcome::Unregistered { .. }),
            result,
        }
    }
}

/// `forget_library_volume` reply. `success` is true when it is forgotten.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ForgetLibraryVolumeOutcome {
    success: bool,
    result: ForgetVolumeOutcome,
}

impl ForgetLibraryVolumeOutcome {
    pub(crate) fn new(result: ForgetVolumeOutcome) -> Self {
        Self {
            success: matches!(result, ForgetVolumeOutcome::Forgotten { .. }),
            result,
        }
    }
}

/// `choose_library_volume_records` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ChooseLibraryVolumeRecordsOutcome {
    success: bool,
    result: VolumeRecordsOutcome,
}

impl ChooseLibraryVolumeRecordsOutcome {
    pub(crate) fn new(result: VolumeRecordsOutcome) -> Self {
        Self {
            success: matches!(result, VolumeRecordsOutcome::Chosen { .. }),
            result,
        }
    }
}

/// `check_unfinished_change` reply. `success` is true when nothing holds the
/// model any more.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckUnfinishedChangeOutcome {
    success: bool,
    result: UnfinishedChangeOutcome,
}

impl CheckUnfinishedChangeOutcome {
    pub(crate) fn new(result: UnfinishedChangeOutcome) -> Self {
        Self {
            success: !matches!(result, UnfinishedChangeOutcome::Kept { .. }),
            result,
        }
    }
}

/// `move_model_to_volume` and `cancel_model_move` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelMoveRequestOutcome {
    success: bool,
    result: ModelMoveOutcome,
}

impl ModelMoveRequestOutcome {
    pub(crate) fn new(result: ModelMoveOutcome) -> Self {
        Self {
            success: matches!(result, ModelMoveOutcome::Accepted { .. }),
            result,
        }
    }
}

/// `open_found_library_volume` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct OpenFoundLibraryVolumeOutcome {
    success: bool,
    result: OpenFoundVolumeOutcome,
}

impl OpenFoundLibraryVolumeOutcome {
    pub(crate) fn new(result: OpenFoundVolumeOutcome) -> Self {
        Self {
            success: matches!(result, OpenFoundVolumeOutcome::Opened { .. }),
            result,
        }
    }
}

/// `dismiss_found_library_volume` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DismissFoundLibraryVolumeOutcome {
    success: bool,
    result: DismissFoundVolumeOutcome,
}

impl DismissFoundLibraryVolumeOutcome {
    pub(crate) fn new(result: DismissFoundVolumeOutcome) -> Self {
        Self {
            success: matches!(result, DismissFoundVolumeOutcome::Recorded { .. }),
            result,
        }
    }
}

/// Canonical replies the desktop decoders must accept exactly.
#[cfg(feature = "export-contract")]
pub(crate) fn library_volumes_fixtures(
) -> Result<Vec<(&'static str, serde_json::Value)>, serde_json::Error> {
    use pumas_library::model_library::{
        FoundLeftOut, FoundModel, FoundModelFile, FoundModelFileState, FoundVolume,
        FoundVolumeCode, FoundVolumeContents, FoundVolumeKind, FoundVolumeOwner, FoundVolumeSearch,
        FoundVolumeSearchState, HeldBackModel, LibraryVolume, LibraryVolumeIssue,
        LibraryVolumeIssueCode, LibraryVolumeKind, LibraryVolumeState, MainDriveMarker,
        MainDriveMarkerState, ModelMoveDirection, ModelMovePhase, ModelMoveStatus, ModelPlacement,
        ModelPlacementState, UncheckedDrive, UnfinishedChange, VolumeCompletion,
        VolumeOfflineCategory, VolumeOfflineCode, VolumeRefusal, VolumeRefusalCode,
        LIBRARY_VOLUMES_CONTRACT_VERSION, PRIMARY_VOLUME_ID,
    };
    let volume_id = "6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f";
    let travel_id = "0b5c3d1e-2f4a-4b6c-8d9e-0f1a2b3c4d5e";
    let travel_reason = "/media/travel is not there; the drive may be unplugged or unmounted";
    let travel_refusal = VolumeRefusal::new(
        VolumeRefusalCode::VolumeOffline,
        format!("Travel drive is not available: {travel_reason}"),
    );
    let second_drive = LibraryVolume {
        volume_id: volume_id.into(),
        kind: LibraryVolumeKind::Additional,
        label: "Second drive".into(),
        root: "/media/second-drive".into(),
        state: LibraryVolumeState::Online,
        offline_code: None,
        offline_reason: None,
        offline_category: None,
        total_bytes: Some(267_000_000_000),
        available_bytes: Some(200_000_000_000),
        model_count: 1,
        payload_bytes: 4_000_000_000,
        changes_refused: None,
        completing: Some(VolumeCompletion {
            completed: 2,
            remaining: 1,
            current: Some("llm/example/next".into()),
            held_back: vec![HeldBackModel {
                model_id: "llm/example/on-second-drive".into(),
                code: VolumeRefusalCode::InsufficientSpace,
                reason: "Second drive has 1.0 MiB free; 7.5 MiB are needed".into(),
            }],
        }),
    };
    let found = FoundVolume {
        found_id: "5f1d7c2e9b8a4d3c".into(),
        label: "Old drive".into(),
        root: "/media/old-drive".into(),
        kind: Some(FoundVolumeKind::PlacedFiles),
        volume_id: Some("2f0d9a55-7c1b-4f0e-8a83-5f6b1c2d3e4f".into()),
        owner: Some(FoundVolumeOwner {
            library_root: Some("/home/other/pumas/shared-resources/models".into()),
            library_id: None,
            this_library: false,
        }),
        model_count: Some(1),
        payload_bytes: Some(4_000_000_000),
        can_open: true,
        is_volume: false,
        code: FoundVolumeCode::Ready,
        reason: "Files of 1 model that belong to the Pumas library in \
                 /home/other/pumas/shared-resources/models"
            .into(),
        dismissed: false,
    };
    let damaged = FoundVolume {
        found_id: "9c0b1a2d3e4f5061".into(),
        label: "Stick".into(),
        root: "/media/stick".into(),
        kind: None,
        volume_id: None,
        owner: None,
        model_count: None,
        payload_bytes: None,
        can_open: false,
        is_volume: false,
        code: FoundVolumeCode::MarkerDamaged,
        reason: "/media/stick/.pumas-volume/volume.json is not a marker Pumas writes".into(),
        dismissed: true,
    };
    let report = LibraryVolumesReport {
        contract_version: LIBRARY_VOLUMES_CONTRACT_VERSION,
        volumes: vec![
            LibraryVolume {
                volume_id: PRIMARY_VOLUME_ID.into(),
                kind: LibraryVolumeKind::Primary,
                label: "Main volume".into(),
                root: "/home/user/pumas/shared-resources/models".into(),
                total_bytes: Some(3_000_000_000_000),
                available_bytes: Some(50_000_000_000),
                model_count: 60,
                payload_bytes: 0,
                completing: None,
                ..second_drive.clone()
            },
            second_drive.clone(),
            LibraryVolume {
                volume_id: travel_id.into(),
                label: "Travel drive".into(),
                root: "/media/travel".into(),
                state: LibraryVolumeState::Offline,
                offline_code: Some(VolumeOfflineCode::RootMissing),
                offline_reason: Some(travel_reason.into()),
                offline_category: Some(VolumeOfflineCategory::NotConnected),
                total_bytes: None,
                available_bytes: None,
                payload_bytes: 1_000_000_000,
                changes_refused: None,
                completing: None,
                ..second_drive.clone()
            },
        ],
        placements: vec![
            ModelPlacement {
                model_id: "llm/example/on-second-drive".into(),
                volume_id: volume_id.into(),
                state: ModelPlacementState::Online,
                reason: None,
                placed_files: 1,
                payload_bytes: 4_000_000_000,
                changes_refused: None,
                deletion_refused: None,
            },
            ModelPlacement {
                model_id: "llm/example/travelling".into(),
                volume_id: travel_id.into(),
                state: ModelPlacementState::Offline,
                reason: Some(travel_reason.into()),
                placed_files: 2,
                changes_refused: Some(travel_refusal.clone()),
                deletion_refused: Some(travel_refusal.clone()),
                payload_bytes: 1_000_000_000,
            },
        ],
        moves: vec![ModelMoveStatus {
            move_id: "9d8c7b6a-5f4e-4d3c-2b1a-0f9e8d7c6b5a".into(),
            model_id: "llm/example/moving".into(),
            volume_id: volume_id.into(),
            direction: ModelMoveDirection::ToVolume,
            phase: ModelMovePhase::Copying,
            bytes_total: 8_000_000_000,
            bytes_done: 2_000_000_000,
            reason_code: None,
            reason: None,
            started_at: "2026-12-12T10:00:00+00:00".into(),
            finished_at: None,
        }],
        issues: vec![LibraryVolumeIssue {
            code: LibraryVolumeIssueCode::CleanupPending,
            volume_id: Some(travel_id.into()),
            model_id: Some("llm/example/deleted".into()),
            path: None,
            bytes: None,
            reason:
                "leftover files of llm/example/deleted on Travel drive are removed when that volume is connected"
                    .into(),
        }],
        found: vec![found.clone(), damaged],
        found_search: FoundVolumeSearch {
            state: FoundVolumeSearchState::Finished,
            finished_at: Some("2026-12-25T10:00:00+00:00".into()),
            drives: 3,
            not_checked: vec![UncheckedDrive {
                root: "/media/slow".into(),
                code: FoundVolumeCode::TimedOut,
                reason: "/media/slow does not answer. It may be asleep or failing".into(),
            }],
            reason: None,
        },
        main_drive_marker: Some(MainDriveMarker {
            state: MainDriveMarkerState::NotWritable,
            drive: Some("/".into()),
            reason: Some("Pumas may not write at the top of /: Permission denied".into()),
        }),
        opened_alone: None,
        unfinished_changes: vec![UnfinishedChange {
            model_id: "audio/openai/whisper".into(),
            reason: "An earlier change of audio/openai/whisper did not finish and may be half \
                     done, so Pumas changes nothing there"
                .into(),
        }],
    };
    let status = report.moves[0].clone();
    Ok(vec![
        (
            "library_volumes_report",
            serde_json::to_value(LibraryVolumesOutcome::new(report))?,
        ),
        (
            "register_library_volume_registered",
            serde_json::to_value(RegisterLibraryVolumeOutcome::new(
                RegisterVolumeOutcome::Registered {
                    volume: second_drive,
                },
            ))?,
        ),
        (
            "register_library_volume_refused",
            serde_json::to_value(RegisterLibraryVolumeOutcome::new(
                RegisterVolumeOutcome::Refused {
                    code: VolumeRefusalCode::SameVolumeAsPrimary,
                    reason: "/home/user/models-2 is on the same filesystem as the library; \
                             a volume must be another filesystem"
                        .into(),
                },
            ))?,
        ),
        (
            "check_library_volume_ready",
            serde_json::to_value(CheckLibraryVolumeOutcome::new(CheckVolumeOutcome::Ready {
                volume_id: volume_id.into(),
                label: "Second drive".into(),
                root: "/media/second-drive".into(),
            }))?,
        ),
        (
            "check_library_volume_refused",
            serde_json::to_value(CheckLibraryVolumeOutcome::new(
                CheckVolumeOutcome::Refused {
                    code: VolumeRefusalCode::VolumeInUse,
                    reason: "another Pumas is using /media/second-drive. Close it first".into(),
                },
            ))?,
        ),
        (
            "unregister_library_volume_refused",
            serde_json::to_value(UnregisterLibraryVolumeOutcome::new(
                UnregisterVolumeOutcome::Refused {
                    code: VolumeRefusalCode::VolumeInUse,
                    reason:
                        "Second drive holds files of 1 model(s) (llm/example/on-second-drive); \
                             move them to Main volume, or delete them, first"
                            .into(),
                },
            ))?,
        ),
        (
            "move_model_to_volume_accepted",
            serde_json::to_value(ModelMoveRequestOutcome::new(ModelMoveOutcome::Accepted {
                status,
            }))?,
        ),
        (
            "move_model_to_volume_refused",
            serde_json::to_value(ModelMoveRequestOutcome::new(ModelMoveOutcome::Refused {
                code: VolumeRefusalCode::InsufficientSpace,
                reason: "Second drive has 1.0 GiB free, and 7.5 GiB is needed".into(),
            }))?,
        ),
        (
            "forget_library_volume_needs_confirmation",
            serde_json::to_value(ForgetLibraryVolumeOutcome::new(
                ForgetVolumeOutcome::NeedsConfirmation {
                    volume_id: volume_id.into(),
                    confirmation: "9f2b".into(),
                    warning: "Forget Second drive only when its drive will not come back.".into(),
                    removed: vec!["llm/example/on-second-drive".into()],
                    kept: vec![pumas_library::model_library::KeptModel {
                        model_id: "llm/example/split".into(),
                        reason: "1 of its model files are on Main volume".into(),
                    }],
                },
            ))?,
        ),
        (
            "forget_library_volume_forgotten",
            serde_json::to_value(ForgetLibraryVolumeOutcome::new(
                ForgetVolumeOutcome::Forgotten {
                    volume_id: volume_id.into(),
                    removed: vec!["llm/example/on-second-drive".into()],
                    kept: Vec::new(),
                    saved_to: Some("/library/.pumas-volumes/forgotten/20261226T120000Z".into()),
                },
            ))?,
        ),
        (
            "forget_library_volume_refused",
            serde_json::to_value(ForgetLibraryVolumeOutcome::new(
                ForgetVolumeOutcome::Refused {
                    code: VolumeRefusalCode::VolumeConnected,
                    reason: "Second drive is connected".into(),
                },
            ))?,
        ),
        (
            "check_unfinished_change_released",
            serde_json::to_value(CheckUnfinishedChangeOutcome::new(
                UnfinishedChangeOutcome::Released {
                    model_ids: vec!["audio/old/whisper".into(), "audio/openai/whisper".into()],
                    found: "audio/openai/whisper is whole, and nothing is left at \
                            audio/old/whisper"
                        .into(),
                },
            ))?,
        ),
        (
            "check_unfinished_change_kept",
            serde_json::to_value(CheckUnfinishedChangeOutcome::new(
                UnfinishedChangeOutcome::Kept {
                    reason: "audio/old/whisper: nothing of a model is there. \
                             audio/openai/whisper: model.safetensors is missing"
                        .into(),
                },
            ))?,
        ),
        (
            "check_unfinished_change_none_left",
            serde_json::to_value(CheckUnfinishedChangeOutcome::new(
                UnfinishedChangeOutcome::NoneLeft,
            ))?,
        ),
        (
            "choose_library_volume_records_chosen",
            serde_json::to_value(ChooseLibraryVolumeRecordsOutcome::new(
                VolumeRecordsOutcome::Chosen {
                    volume_id: volume_id.into(),
                },
            ))?,
        ),
        (
            "choose_library_volume_records_refused",
            serde_json::to_value(ChooseLibraryVolumeRecordsOutcome::new(
                VolumeRecordsOutcome::Refused {
                    code: VolumeRefusalCode::RecordsNotDiverged,
                    reason: "there is nothing to choose: the records on Second drive continue \
                             from the ones this library knows"
                        .into(),
                },
            ))?,
        ),
        (
            "open_found_library_volume_opened",
            serde_json::to_value(OpenFoundLibraryVolumeOutcome::new(
                OpenFoundVolumeOutcome::Opened {
                    contents: Box::new(FoundVolumeContents {
                        volume: found.clone(),
                        models: vec![FoundModel {
                            model_id: "llm/example/model".into(),
                            name: "model".into(),
                            model_type: None,
                            files: vec![
                                FoundModelFile {
                                    path: "model.safetensors".into(),
                                    size_bytes: Some(4_000_000_000),
                                    state: FoundModelFileState::Present,
                                },
                                FoundModelFile {
                                    path: "vae/model.safetensors".into(),
                                    size_bytes: None,
                                    state: FoundModelFileState::LinkNotFollowed,
                                },
                            ],
                            payload_bytes: 4_000_000_000,
                        }],
                        left_out: vec![FoundLeftOut {
                            name: "notes".into(),
                            code: FoundVolumeCode::MarkerDamaged,
                            reason: "it is not a folder Pumas makes".into(),
                        }],
                    }),
                },
            ))?,
        ),
        (
            "open_found_library_volume_refused",
            serde_json::to_value(OpenFoundLibraryVolumeOutcome::new(
                OpenFoundVolumeOutcome::Refused {
                    code: FoundVolumeCode::NotFound,
                    reason: "this drive is not there any more. Look for drives again".into(),
                },
            ))?,
        ),
        (
            "dismiss_found_library_volume_recorded",
            serde_json::to_value(DismissFoundLibraryVolumeOutcome::new(
                DismissFoundVolumeOutcome::Recorded {
                    volume: FoundVolume {
                        dismissed: true,
                        ..found
                    },
                },
            ))?,
        ),
        (
            "dismiss_found_library_volume_refused",
            serde_json::to_value(DismissFoundLibraryVolumeOutcome::new(
                DismissFoundVolumeOutcome::Refused {
                    code: FoundVolumeCode::SearchOff,
                    reason: "this Pumas was started without the search for library drives".into(),
                },
            ))?,
        ),
    ])
}
