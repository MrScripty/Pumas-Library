//! What S3 imports that did not finish left on the disk, and how to discard it.
//!
//! An import keeps its files in a working folder of its own: a desktop import in
//! `launcher-data/.s3-import-<operation>`, a prefix import in the library's
//! `.tmp_import_s3-<digest of operation>`. A failed, cancelled or killed import
//! leaves that folder there. This module lists those folders and removes one on
//! request, named by its operation alone; no caller supplies a path. Nothing is
//! removed without a request, because the files may be the only copy a retry
//! could continue from.

use super::s3_models::{prefix_stage_name, CONSUMER};
use crate::{
    acquisition::{
        AcquisitionConsumerReceipt, AcquisitionPhase, AcquisitionRecord, AcquisitionStore,
        AcquisitionWorkspace, ReservedDirectory, WorkspaceIdentity,
    },
    model_library::{DownloadRecoveryDestination, ModelLibrary, TEMP_IMPORT_PREFIX},
    PumasApi, PumasError, Result, S3ModelImportControl,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const DESKTOP_PREFIX: &str = ".s3-import-";
const STAGE_PREFIX: &str = "s3-";

/// The files one S3 import left in its working folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3ImportLeftover {
    /// The import, when Pumas has a record of it. Only such files can be
    /// discarded.
    pub operation_id: Option<Uuid>,
    pub state: S3LeftoverState,
    /// The working folder, to find what Pumas cannot discard.
    pub path: PathBuf,
    pub file_count: u64,
    pub bytes: u64,
    /// The largest file, by its name within the working folder.
    pub largest_file: Option<String>,
    /// The library model that these files were published as.
    pub model_id: Option<String>,
    /// Why the files cannot be discarded now.
    pub refusal: Option<S3DiscardRefusal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum S3LeftoverState {
    /// The transfer did not finish.
    Incomplete,
    /// Every file arrived, but the model was not added to the library.
    NotPublished,
    /// The model is in the library; these are the files it was copied from.
    Published,
    /// Pumas cannot tell, because it has no usable record of the import.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3DiscardRefusal {
    pub reason: S3DiscardRefusalReason,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum S3DiscardRefusalReason {
    /// The import runs; cancel it first.
    Running,
    /// The import is adding its files to the library.
    Publishing,
    /// Another request is discarding the same files.
    Discarding,
    /// No record says that an S3 import made this folder.
    NoRecord,
    /// The record names another folder than the one that is there.
    RecordMismatch,
}

impl S3DiscardRefusalReason {
    pub fn refusal(self) -> S3DiscardRefusal {
        S3DiscardRefusal {
            reason: self,
            message: match self {
                Self::Running => "This import is still running. Cancel it first, then discard its files.",
                Self::Publishing => "This import is adding its files to the library. Wait until it has finished.",
                Self::Discarding => "These files are already being discarded.",
                Self::NoRecord => "Pumas has no record of the import that made this folder, so it does not remove it. If you don't need the files, delete the folder yourself.",
                Self::RecordMismatch => "Pumas's record of this import names a folder on another drive or in another library, so it does not remove this one.",
            }
            .into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S3DiscardOutcome {
    /// The working folder is gone, and with it this many bytes.
    Discarded { freed_bytes: u64 },
    /// Nothing was removed.
    Refused(S3DiscardRefusal),
    /// This import left nothing behind.
    NotFound,
}

/// What an S3 operation is used for now.
#[derive(Clone)]
pub(crate) enum S3OperationUse {
    Import(S3ModelImportControl),
    Discard,
}

/// The S3 operations in use in this process. An operation has one use at a
/// time, so a discard and an import of the same operation exclude each other.
#[derive(Clone, Default)]
pub(crate) struct S3Operations(Arc<Mutex<BTreeMap<Uuid, S3OperationUse>>>);

pub(crate) struct S3OperationGuard {
    operations: S3Operations,
    operation: Uuid,
}

impl S3Operations {
    /// Reserve `operation`, or return what it is in use for.
    pub(crate) fn enter(
        &self,
        operation: Uuid,
        usage: S3OperationUse,
    ) -> std::result::Result<S3OperationGuard, S3OperationUse> {
        let mut operations = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(current) = operations.get(&operation) {
            return Err(current.clone());
        }
        operations.insert(operation, usage);
        Ok(S3OperationGuard {
            operations: self.clone(),
            operation,
        })
    }

    fn current(&self) -> BTreeMap<Uuid, S3OperationUse> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

impl Drop for S3OperationGuard {
    fn drop(&mut self) {
        self.operations
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.operation);
    }
}

pub(super) fn refusal_while_in_use(usage: &S3OperationUse) -> S3DiscardRefusal {
    match usage {
        S3OperationUse::Import(control) if control.is_finalizing() => {
            S3DiscardRefusalReason::Publishing
        }
        S3OperationUse::Import(_) => S3DiscardRefusalReason::Running,
        S3OperationUse::Discard => S3DiscardRefusalReason::Discarding,
    }
    .refusal()
}

/// Where an operation's working folder is, through the authority that made it.
enum WorkingFolder {
    Desktop {
        root: PathBuf,
        name: String,
    },
    Library(DownloadRecoveryDestination),
    /// The record is there, its folder is not.
    Missing,
}

struct Found {
    leftover: S3ImportLeftover,
    folder: WorkingFolder,
    record: Option<AcquisitionRecord>,
    /// The issued receipt of a use whose output is proven to be in the library.
    published: Option<AcquisitionConsumerReceipt>,
}

impl Found {
    /// Files on the disk, or an unsettled record: that one can keep other
    /// imports from starting even when none of its bytes are left.
    fn is_listed(&self) -> bool {
        self.leftover.file_count > 0
            || self.record.as_ref().is_some_and(|record| {
                !matches!(
                    record.phase,
                    AcquisitionPhase::Adopted { .. } | AcquisitionPhase::Withdrawn
                )
            })
    }
}

impl PumasApi {
    /// List what earlier S3 imports left on the disk, largest first, whether
    /// they failed, were cancelled or ended with Pumas. Running imports are
    /// left out. This only reads.
    pub async fn s3_import_leftovers(&self) -> Result<Vec<S3ImportLeftover>> {
        let in_use = self.acquisition().s3_operations().current();
        let mut leftovers: Vec<_> = self
            .find_s3_leftovers()
            .await?
            .into_iter()
            .filter(Found::is_listed)
            .map(|found| found.leftover)
            .collect();
        leftovers.retain_mut(|leftover| {
            match leftover.operation_id.and_then(|id| in_use.get(&id)) {
                Some(S3OperationUse::Import(_)) => false,
                Some(usage) => {
                    leftover.refusal = Some(refusal_while_in_use(usage));
                    true
                }
                None => true,
            }
        });
        leftovers.sort_by(|left, right| {
            right
                .bytes
                .cmp(&left.bytes)
                .then_with(|| left.path.cmp(&right.path))
        });
        Ok(leftovers)
    }

    /// Remove the working folder of one S3 import and release its record, so
    /// its space is free and it no longer holds back other imports. The model
    /// library is not changed: a model that the import did publish stays.
    ///
    /// A failed removal is an error and keeps the record, so the same call can
    /// be repeated.
    pub async fn discard_s3_import(&self, operation: Uuid) -> Result<S3DiscardOutcome> {
        let _discarding = match self
            .acquisition()
            .s3_operations()
            .enter(operation, S3OperationUse::Discard)
        {
            Ok(guard) => guard,
            Err(usage) => return Ok(S3DiscardOutcome::Refused(refusal_while_in_use(&usage))),
        };
        let Some(found) = self
            .find_s3_leftovers()
            .await?
            .into_iter()
            .find(|found| found.leftover.operation_id == Some(operation))
        else {
            return Ok(S3DiscardOutcome::NotFound);
        };
        if let Some(refusal) = found.leftover.refusal {
            return Ok(S3DiscardOutcome::Refused(refusal));
        }
        let Found {
            leftover,
            folder,
            record,
            published,
        } = found;
        let workspace = record.as_ref().map(|record| record.workspace.clone());
        let cleanup = move || remove_working_folder(folder, workspace.as_ref());
        let consumer = self.acquisition().open_consumer(CONSUMER)?;
        let result = match record {
            Some(record) => consumer.discard(record, published, cleanup).await,
            None => {
                consumer
                    .run_blocking("discard unused S3 working folder", cleanup)
                    .await
            }
        };
        let drained = consumer.shutdown().await;
        result?;
        drained?;
        Ok(S3DiscardOutcome::Discarded {
            freed_bytes: leftover.bytes,
        })
    }

    async fn find_s3_leftovers(&self) -> Result<Vec<Found>> {
        let store = self.acquisition().store().clone();
        let library = self.model_library().clone();
        let root = self.launcher_data_dir();
        self.model_library()
            .run_import_blocking("find S3 import leftovers", move || {
                find_leftovers(&store, &library, &root)
            })
            .await?
    }
}

fn find_leftovers(
    store: &AcquisitionStore,
    library: &ModelLibrary,
    desktop_root: &Path,
) -> Result<Vec<Found>> {
    let records: BTreeMap<String, AcquisitionRecord> = store
        .acquisitions()?
        .into_values()
        .filter(|record| record.demand.consumer == CONSUMER)
        .map(|record| (record.demand.operation.clone(), record))
        .collect();
    let mut found = Vec::new();
    let mut with_folder = BTreeSet::new();

    for name in folders_named(desktop_root, DESKTOP_PREFIX)? {
        let Some(operation) = canonical_uuid(&name[DESKTOP_PREFIX.len()..]) else {
            continue;
        };
        let identity =
            AcquisitionWorkspace::identity_for_reserved_directory(desktop_root, Path::new(&name))?;
        let record = records.get(&operation.to_string());
        with_folder.extend(record.map(|record| record.id));
        found.push(describe(
            store,
            library,
            Some(operation),
            record,
            Some(&identity),
            desktop_root.join(&name),
            WorkingFolder::Desktop {
                root: desktop_root.to_path_buf(),
                name,
            },
        )?);
    }

    let stages: BTreeMap<String, &AcquisitionRecord> = records
        .iter()
        .map(|(operation, record)| {
            let stage = prefix_stage_name(operation);
            (format!("{TEMP_IMPORT_PREFIX}{stage}"), record)
        })
        .collect();
    let stage_prefix = format!("{TEMP_IMPORT_PREFIX}{STAGE_PREFIX}");
    let names = folders_named(library.library_root(), &stage_prefix)?;
    for name in names {
        let authority = library.mutation_authority()?;
        let Some(stage) = authority
            .root()
            .open_named_import_stage(&name[TEMP_IMPORT_PREFIX.len()..], false)?
        else {
            continue;
        };
        let identity = stage.persisted_identity()?;
        let identity = WorkspaceIdentity {
            root_identity: identity.library_root,
            relative_target: identity.relative_target,
        };
        let record = stages.get(&name).copied();
        with_folder.extend(record.map(|record| record.id));
        found.push(describe(
            store,
            library,
            record.and_then(|record| canonical_uuid(&record.demand.operation)),
            record,
            Some(&identity),
            stage.display_path().to_path_buf(),
            WorkingFolder::Library(stage),
        )?);
    }

    // A record whose folder is gone still counts while it is not settled.
    for record in records.values() {
        let settled = matches!(
            record.phase,
            AcquisitionPhase::Adopted { .. } | AcquisitionPhase::Withdrawn
        );
        if settled || with_folder.contains(&record.id) {
            continue;
        }
        let Some(operation) = canonical_uuid(&record.demand.operation) else {
            continue;
        };
        let desktop = format!("{DESKTOP_PREFIX}{operation}");
        let here = if record.workspace.relative_target == desktop {
            let root = desktop_root.to_path_buf();
            let identity = AcquisitionWorkspace::identity_for_reserved_directory(
                desktop_root,
                Path::new(&desktop),
            )?;
            (root.join(&desktop), identity)
        } else {
            let name = format!(
                "{TEMP_IMPORT_PREFIX}{}",
                prefix_stage_name(&operation.to_string())
            );
            let path = library.library_root().join(name);
            let identity = library
                .mutation_authority()?
                .root()
                .resolve(&path)?
                .persisted_identity()?;
            (
                path,
                WorkspaceIdentity {
                    root_identity: identity.library_root,
                    relative_target: identity.relative_target,
                },
            )
        };
        let (path, identity) = here;
        found.push(describe(
            store,
            library,
            Some(operation),
            Some(record),
            Some(&identity),
            path,
            WorkingFolder::Missing,
        )?);
    }
    Ok(found)
}

fn describe(
    store: &AcquisitionStore,
    library: &ModelLibrary,
    operation_id: Option<Uuid>,
    record: Option<&AcquisitionRecord>,
    identity: Option<&WorkspaceIdentity>,
    path: PathBuf,
    folder: WorkingFolder,
) -> Result<Found> {
    let (file_count, bytes, largest_file) = measure(&path);
    let mut state = S3LeftoverState::Unknown;
    let mut published = None;
    let mut model_id = None;
    let mut refusal = None;
    match record {
        Some(record) if Some(&record.workspace) != identity => {
            refusal = Some(S3DiscardRefusalReason::RecordMismatch);
        }
        Some(record) => match &record.phase {
            AcquisitionPhase::Transferring
            | AcquisitionPhase::FilesReady
            | AcquisitionPhase::Withdrawn => state = S3LeftoverState::Incomplete,
            AcquisitionPhase::Using { .. } => {
                // The library check is bounded and can fail. The files are the
                // import's own either way, so that only leaves the state open.
                let receipt = store.consumer_receipt(record.id)?;
                match receipt
                    .as_ref()
                    .map(|receipt| library.confirmed_acquired_model(record.id, receipt))
                {
                    Some(Ok(Some(model))) => {
                        state = S3LeftoverState::Published;
                        model_id = Some(model);
                        published = receipt;
                    }
                    Some(Ok(None)) | None => state = S3LeftoverState::NotPublished,
                    Some(Err(error)) => tracing::warn!(
                        "Could not check whether the library holds S3 import {}: {error}",
                        record.demand.operation
                    ),
                }
            }
            // A prefix import publishes by moving its folder, so one that is
            // still there was not published. A desktop import copies.
            AcquisitionPhase::Adopted { .. } => {
                state = match folder {
                    WorkingFolder::Library(_) => S3LeftoverState::NotPublished,
                    _ => S3LeftoverState::Published,
                }
            }
        },
        // An empty folder that carries this operation's name holds nothing to
        // lose: an import reserves it before its record exists.
        None if operation_id.is_some() && file_count == 0 => state = S3LeftoverState::Incomplete,
        None => refusal = Some(S3DiscardRefusalReason::NoRecord),
    }
    Ok(Found {
        leftover: S3ImportLeftover {
            operation_id,
            state,
            path,
            file_count,
            bytes,
            largest_file,
            model_id,
            refusal: refusal.map(S3DiscardRefusalReason::refusal),
        },
        folder,
        record: record.cloned(),
        published,
    })
}

/// Remove the folder through the authority that made it. Both ways refuse a
/// folder that was replaced since it was opened, and follow no link out of it.
fn remove_working_folder(
    folder: WorkingFolder,
    recorded: Option<&WorkspaceIdentity>,
) -> Result<()> {
    match folder {
        WorkingFolder::Desktop { root, name } => {
            let reservation =
                ReservedDirectory::capture(&root, Path::new(&name), Arc::new(()), || Ok(()))?;
            if recorded.is_some_and(|recorded| recorded != reservation.workspace_identity()) {
                return Err(PumasError::Validation {
                    field: "s3.workspace".into(),
                    message: "The import's working folder changed while it was being discarded"
                        .into(),
                });
            }
            reservation.clear_contents()?;
            reservation.remove_empty()
        }
        WorkingFolder::Library(stage) => stage.remove_model_directory_all(),
        WorkingFolder::Missing => Ok(()),
    }
}

/// The real folders in `root` whose name starts with `prefix`; never a link.
fn folders_named(root: &Path, prefix: &str) -> Result<Vec<String>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with(prefix) && entry.file_type()?.is_dir() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn canonical_uuid(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text)
        .ok()
        .filter(|operation| operation.to_string() == text)
}

/// The number and total size of the files below `path`, and the largest one.
fn measure(path: &Path) -> (u64, u64, Option<String>) {
    let mut count = 0;
    let mut bytes = 0;
    let mut largest: Option<(u64, String)> = None;
    for entry in walkdir::WalkDir::new(path).into_iter().flatten() {
        if entry.depth() == 0 || entry.file_type().is_dir() {
            continue;
        }
        let size = entry.metadata().map_or(0, |metadata| metadata.len());
        count += 1;
        bytes += size;
        if largest.as_ref().is_none_or(|(most, _)| size > *most) {
            if let Ok(relative) = entry.path().strip_prefix(path) {
                let name = relative.to_string_lossy().replace('\\', "/");
                largest = Some((size, name.trim_end_matches(".part").to_owned()));
            }
        }
    }
    (count, bytes, largest.map(|(_, name)| name))
}
