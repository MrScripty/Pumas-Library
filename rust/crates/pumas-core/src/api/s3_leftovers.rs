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
        AcquisitionPhase, AcquisitionRecord, AcquisitionStore, AcquisitionWorkspace, DiscardEnding,
        ReservedDirectory, WorkspaceIdentity,
    },
    model_library::{
        AcquiredPublication, DownloadRecoveryDestination, ModelLibrary, TEMP_IMPORT_PREFIX,
    },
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
    /// The library model that these files were published as. With the state
    /// [`S3LeftoverState::Unknown`], that model has changed since.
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
    /// Pumas cannot tell, because it has no usable record of the import or the
    /// library no longer proves what became of it.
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
    /// Pumas could not look into the folder, so it does not know what it holds.
    Unreadable,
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
                Self::Unreadable => "Pumas could not look into these files, so it does not remove them.",
                Self::RecordMismatch => "Pumas's record of this import names a folder on another drive or in another library, so it does not remove this one. If you don't need the files, delete the folder yourself.",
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
/// Each owns its operation until its last effect ends, also when its caller has
/// stopped waiting.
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

/// A working folder, or a record without one, before it is looked into.
struct Candidate {
    operation: Option<Uuid>,
    record: Option<AcquisitionRecord>,
    path: PathBuf,
    place: Place,
}

enum Place {
    Desktop(String),
    Library(String),
    Missing,
}

struct Found {
    leftover: S3ImportLeftover,
    folder: WorkingFolder,
    record: Option<AcquisitionRecord>,
    ending: DiscardEnding,
}

impl Candidate {
    /// Whether there is anything to discard. A folder counts even when it is
    /// empty, and so does a record that is not settled: either can keep other
    /// imports from starting.
    fn is_left(&self) -> bool {
        !matches!(self.place, Place::Missing)
            || self.record.as_ref().is_some_and(|record| {
                !matches!(
                    record.phase,
                    AcquisitionPhase::Adopted { .. } | AcquisitionPhase::Withdrawn
                )
            })
    }

    /// What the list shows of a folder that could not be looked into.
    fn unreadable(&self, error: &PumasError) -> S3ImportLeftover {
        let mut refusal = S3DiscardRefusalReason::Unreadable.refusal();
        refusal.message = format!("{} {error}", refusal.message);
        S3ImportLeftover {
            operation_id: self.operation,
            state: S3LeftoverState::Unknown,
            path: self.path.clone(),
            file_count: 0,
            bytes: 0,
            largest_file: None,
            model_id: None,
            refusal: Some(refusal),
        }
    }
}

impl PumasApi {
    /// List what earlier S3 imports left on the disk, largest first, whether
    /// they failed, were cancelled or ended with Pumas. Running imports are
    /// left out. This only reads.
    pub async fn s3_import_leftovers(&self) -> Result<Vec<S3ImportLeftover>> {
        let in_use = self.acquisition().s3_operations().current();
        let mut leftovers = self
            .look_for_leftovers(|store, library, root| {
                let mut leftovers = Vec::new();
                for candidate in candidates(store, library, root)? {
                    let leftover = match examine(store, library, root, &candidate) {
                        Ok(found) => found.leftover,
                        // One folder that cannot be read hides no other.
                        Err(error) => candidate.unreadable(&error),
                    };
                    let empty_stranger = leftover.file_count == 0
                        && matches!(
                            leftover.refusal,
                            Some(S3DiscardRefusal {
                                reason: S3DiscardRefusalReason::NoRecord,
                                ..
                            })
                        );
                    if !empty_stranger {
                        leftovers.push(leftover);
                    }
                }
                Ok(leftovers)
            })
            .await?;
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
    /// When a removal fails, the same call can be repeated.
    pub async fn discard_s3_import(&self, operation: Uuid) -> Result<S3DiscardOutcome> {
        self.discard_s3_import_releasing(operation, || {}).await
    }

    /// [`Self::discard_s3_import`] for a caller that holds the folder open for
    /// a retry. `release` is called once nothing stands in the way of the
    /// removal, right before it; when it was not called, nothing was removed.
    #[doc(hidden)]
    pub async fn discard_s3_import_releasing(
        &self,
        operation: Uuid,
        release: impl FnOnce() + Send + 'static,
    ) -> Result<S3DiscardOutcome> {
        let discarding = match self
            .acquisition()
            .s3_operations()
            .enter(operation, S3OperationUse::Discard)
        {
            Ok(guard) => guard,
            Err(usage) => return Ok(S3DiscardOutcome::Refused(refusal_while_in_use(&usage))),
        };
        let found = self
            .look_for_leftovers(move |store, library, root| {
                candidates(store, library, root)?
                    .iter()
                    .find(|candidate| candidate.operation == Some(operation))
                    .map(|candidate| examine(store, library, root, candidate))
                    .transpose()
            })
            .await?;
        let Some(found) = found else {
            return Ok(S3DiscardOutcome::NotFound);
        };
        if let Some(refusal) = found.leftover.refusal {
            return Ok(S3DiscardOutcome::Refused(refusal));
        }
        let Found {
            leftover,
            folder,
            record,
            ending,
        } = found;
        let workspace = record.as_ref().map(|record| record.workspace.clone());
        // The removal owns the operation until it ends, also when this call is
        // dropped before.
        let cleanup = move || {
            let _discarding = discarding;
            release();
            remove_working_folder(folder, workspace.as_ref())
        };
        let consumer = self.acquisition().open_consumer(CONSUMER)?;
        let result = match record {
            Some(record) => consumer.discard(record, ending, cleanup).await,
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

    /// Whether a prefix import's files are still in its stage. Publishing moves
    /// them from there, so without the stage no retry can continue.
    #[doc(hidden)]
    pub async fn s3_prefix_stage_remains(&self, operation: Uuid) -> bool {
        let stage = self.model_library().library_root().join(format!(
            "{TEMP_IMPORT_PREFIX}{}",
            prefix_stage_name(&operation.to_string())
        ));
        !matches!(
            tokio::fs::symlink_metadata(stage).await,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    }

    async fn look_for_leftovers<T: Send + 'static>(
        &self,
        look: impl FnOnce(&AcquisitionStore, &ModelLibrary, &Path) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.acquisition().store().clone();
        let library = self.model_library().clone();
        let root = self.launcher_data_dir();
        self.model_library()
            .run_import_blocking("find S3 import leftovers", move || {
                look(&store, &library, &root)
            })
            .await?
    }
}

/// Every working folder by its name, and every unsettled record without one.
fn candidates(
    store: &AcquisitionStore,
    library: &ModelLibrary,
    desktop_root: &Path,
) -> Result<Vec<Candidate>> {
    let records: BTreeMap<String, AcquisitionRecord> = store
        .acquisitions()?
        .into_values()
        .filter(|record| record.demand.consumer == CONSUMER)
        .map(|record| (record.demand.operation.clone(), record))
        .collect();
    let mut found = Vec::new();
    for name in folders_named(desktop_root, DESKTOP_PREFIX)? {
        let Some(operation) = canonical_uuid(&name[DESKTOP_PREFIX.len()..]) else {
            continue;
        };
        found.push(Candidate {
            operation: Some(operation),
            record: records.get(&operation.to_string()).cloned(),
            path: desktop_root.join(&name),
            place: Place::Desktop(name),
        });
    }
    let stages: BTreeMap<String, &AcquisitionRecord> = records
        .iter()
        .map(|(operation, record)| {
            let stage = prefix_stage_name(operation);
            (format!("{TEMP_IMPORT_PREFIX}{stage}"), record)
        })
        .collect();
    let stage_prefix = format!("{TEMP_IMPORT_PREFIX}{STAGE_PREFIX}");
    for name in folders_named(library.library_root(), &stage_prefix)? {
        let record = stages.get(&name).copied();
        found.push(Candidate {
            operation: record.and_then(|record| canonical_uuid(&record.demand.operation)),
            record: record.cloned(),
            path: library.library_root().join(&name),
            place: Place::Library(name),
        });
    }
    let with_folder: BTreeSet<_> = found
        .iter()
        .filter_map(|candidate| candidate.record.as_ref().map(|record| record.id))
        .collect();
    for record in records.into_values() {
        if with_folder.contains(&record.id) {
            continue;
        }
        let Some(operation) = canonical_uuid(&record.demand.operation) else {
            continue;
        };
        let desktop = format!("{DESKTOP_PREFIX}{operation}");
        let path = if record.workspace.relative_target == desktop {
            desktop_root.join(desktop)
        } else {
            library.library_root().join(format!(
                "{TEMP_IMPORT_PREFIX}{}",
                prefix_stage_name(&record.demand.operation)
            ))
        };
        found.push(Candidate {
            operation: Some(operation),
            record: Some(record),
            path,
            place: Place::Missing,
        });
    }
    found.retain(Candidate::is_left);
    Ok(found)
}

/// Look into one candidate: what it holds, whose it is, and how its record ends
/// when it is discarded. An error means that this is not known.
fn examine(
    store: &AcquisitionStore,
    library: &ModelLibrary,
    desktop_root: &Path,
    candidate: &Candidate,
) -> Result<Found> {
    let library_identity = |folder: &DownloadRecoveryDestination| -> Result<WorkspaceIdentity> {
        let identity = folder.persisted_identity()?;
        Ok(WorkspaceIdentity {
            root_identity: identity.library_root,
            relative_target: identity.relative_target,
        })
    };
    let in_desktop_root = candidate.path.parent() == Some(desktop_root);
    let (folder, identity) = match &candidate.place {
        Place::Desktop(name) => (
            WorkingFolder::Desktop {
                root: desktop_root.to_path_buf(),
                name: name.clone(),
            },
            AcquisitionWorkspace::identity_for_reserved_directory(desktop_root, Path::new(name))?,
        ),
        Place::Library(name) => {
            let stage = library
                .mutation_authority()?
                .root()
                .open_named_import_stage(&name[TEMP_IMPORT_PREFIX.len()..], false)?
                .ok_or_else(|| PumasError::FileNotFound(candidate.path.clone()))?;
            let identity = library_identity(&stage)?;
            (WorkingFolder::Library(stage), identity)
        }
        Place::Missing if in_desktop_root => {
            let name = candidate.path.file_name().unwrap_or_default();
            let identity = AcquisitionWorkspace::identity_for_reserved_directory(
                desktop_root,
                Path::new(name),
            )?;
            (WorkingFolder::Missing, identity)
        }
        Place::Missing => {
            let authority = library.mutation_authority()?;
            let identity = library_identity(&authority.root().resolve(&candidate.path)?)?;
            (WorkingFolder::Missing, identity)
        }
    };
    let (file_count, bytes, largest_file) = match folder {
        WorkingFolder::Missing => (0, 0, None),
        _ => measure(&candidate.path)?,
    };
    let mut state = S3LeftoverState::Unknown;
    let mut ending = DiscardEnding::Withdraw;
    let mut model_id = None;
    let mut refusal = None;
    match &candidate.record {
        // A desktop record without a folder here only holds back other imports.
        // It may name a drive that the launcher data has since left.
        Some(record)
            if record.workspace != identity
                && !(in_desktop_root && matches!(folder, WorkingFolder::Missing)) =>
        {
            refusal = Some(S3DiscardRefusalReason::RecordMismatch);
        }
        Some(record) => match &record.phase {
            AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady => {
                state = S3LeftoverState::Incomplete
            }
            AcquisitionPhase::Withdrawn => {
                state = S3LeftoverState::Incomplete;
                ending = DiscardEnding::Settled;
            }
            AcquisitionPhase::Using { .. } => {
                let receipt = store.consumer_receipt(record.id)?;
                let publication = match &receipt {
                    Some(receipt) => library.acquired_publication(receipt)?,
                    None => AcquiredPublication::None,
                };
                (state, model_id) = match publication {
                    AcquiredPublication::Published(model) => {
                        if let Some(receipt) = receipt {
                            ending = DiscardEnding::Adopt(Box::new(receipt));
                        }
                        (S3LeftoverState::Published, Some(model))
                    }
                    AcquiredPublication::Changed(model) => (S3LeftoverState::Unknown, Some(model)),
                    AcquiredPublication::Unclear => (S3LeftoverState::Unknown, None),
                    AcquiredPublication::None => (S3LeftoverState::NotPublished, None),
                };
            }
            // A desktop import copies its files, so these are the source of a
            // published model. A prefix import publishes by moving its folder:
            // one that is still there was not published, and the record must
            // not promise its files to a retry.
            AcquisitionPhase::Adopted { .. } => match folder {
                WorkingFolder::Library(_) => state = S3LeftoverState::NotPublished,
                _ => {
                    state = S3LeftoverState::Published;
                    ending = DiscardEnding::Settled;
                }
            },
        },
        // An import reserves its folder before its record exists, so an empty
        // one that carries its operation's name holds nothing to lose.
        None if candidate.operation.is_some() && file_count == 0 => {
            state = S3LeftoverState::Incomplete
        }
        None => refusal = Some(S3DiscardRefusalReason::NoRecord),
    }
    Ok(Found {
        leftover: S3ImportLeftover {
            operation_id: candidate.operation,
            state,
            path: candidate.path.clone(),
            file_count,
            bytes,
            largest_file,
            model_id,
            refusal: refusal.map(S3DiscardRefusalReason::refusal),
        },
        folder,
        record: candidate.record.clone(),
        ending,
    })
}

/// Remove the folder through the authority that made it. Both ways refuse a
/// folder that was replaced since it was opened, and follow no link out of it.
/// Without a record only an empty folder goes.
fn remove_working_folder(
    folder: WorkingFolder,
    recorded: Option<&WorkspaceIdentity>,
) -> Result<()> {
    match folder {
        // Empty when it was looked into: this removes nothing but an empty folder.
        WorkingFolder::Desktop { root, name } if recorded.is_none() => {
            std::fs::remove_dir(root.join(name)).map_err(Into::into)
        }
        WorkingFolder::Desktop { root, name } => {
            let reservation =
                ReservedDirectory::capture(&root, Path::new(&name), Arc::new(()), || Ok(()))?;
            if recorded != Some(reservation.workspace_identity()) {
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
fn measure(path: &Path) -> Result<(u64, u64, Option<String>)> {
    let mut count = 0;
    let mut bytes = 0;
    let mut largest: Option<(u64, String)> = None;
    for entry in walkdir::WalkDir::new(path) {
        let entry = entry.map_err(std::io::Error::from)?;
        if entry.depth() == 0 || entry.file_type().is_dir() {
            continue;
        }
        let size = entry.metadata().map_err(std::io::Error::from)?.len();
        count += 1;
        bytes += size;
        if largest.as_ref().is_none_or(|(most, _)| size > *most) {
            if let Ok(relative) = entry.path().strip_prefix(path) {
                let name = relative.to_string_lossy().replace('\\', "/");
                largest = Some((size, name.trim_end_matches(".part").to_owned()));
            }
        }
    }
    Ok((count, bytes, largest.map(|(_, name)| name)))
}
