//! Downloads whose files go straight to a library volume (ADR 0019 §10).
//!
//! They are transferred, paused and resumed like every download. What differs
//! is here: their folder is opened only while they run, they finish by giving
//! the model its home on the volume, and one whose drive was pulled out waits
//! for it.

use super::download::DownloadPublicationOwner;
use super::lifecycle::{TaskContext, TaskRole};
use super::types::{
    DownloadCompletionInfo, DownloadDestination, DownloadState, FileToDownload, VolumeDestination,
};
use super::HuggingFaceClient;
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::download_recovery::DownloadDestinationRoot;
use crate::model_library::download_store::DownloadPersistence;
use crate::model_library::library::{
    DownloadedHome, ExpectedFile, FreshDownload, VolumeDownloadStage,
};
use crate::model_library::mutation_authority::DownloadCancellation;
use crate::model_library::types::DownloadStatus;
use crate::model_library::{
    DownloadRecoveryDestination, ModelImporter, ModelLibrary, VolumeRefusalCode,
};
use crate::{PumasError, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// How long a failed download looks for the reason in a drive that has gone:
/// a pulled drive answers with errors before the system takes it away.
const DRIVE_SETTLES: Duration = Duration::from_secs(3);
const LOOK_AGAIN: Duration = Duration::from_millis(250);
/// How long a cancel waits for another download that still holds the connection
/// that its drive had before it was pulled. That one ends when it next writes.
const OTHERS_LET_GO: Duration = Duration::from_secs(if cfg!(test) { 12 } else { 60 });
/// How often a drive that a download waits for is looked for, besides every
/// look at all volumes, which waits while the library is busy.
const TRY_WAITING: Duration = Duration::from_secs(5);
/// How often a download that waits for the records of its volume asks for them.
const ASK_AGAIN: Duration = Duration::from_secs(30);

/// The downloads that wait for their drive.
#[derive(Default)]
pub(crate) struct VolumeWaits {
    began: tokio::sync::Notify,
    /// The bytes a download had when its drive was last cut off while it
    /// stayed connected. Without more bytes since, it is not tried again.
    cut_off_at: std::sync::Mutex<HashMap<String, u64>>,
    /// Why a download could not go on by itself, to log each reason once.
    told: std::sync::Mutex<HashMap<String, String>>,
    /// Held while a cancel reads the files that it removes. That can take
    /// minutes, and all cancels together have only a few blocking jobs.
    pub(super) removes: tokio::sync::Mutex<()>,
}

/// Whose turn it is to start a download. One to a volume is told apart from
/// another one by the record of the first. So it starts alone among those to
/// that volume, for the space, and among those of its model, wherever they go.
/// A slow drive holds up no others.
#[derive(Default)]
pub(crate) struct StartTurns {
    turns: std::sync::Mutex<HashMap<StartOf, Arc<RwLock<()>>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum StartOf {
    Volume(String),
    Model(String),
}

impl StartTurns {
    fn of(&self, what: StartOf) -> Arc<RwLock<()>> {
        let mut turns = self
            .turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Those that nobody holds or waits for.
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        Arc::clone(turns.entry(what).or_default())
    }

    /// For a start to the main drive. They run together.
    pub(super) async fn to_main_drive(&self, model_id: String) -> OwnedRwLockReadGuard<()> {
        self.of(StartOf::Model(model_id)).read_owned().await
    }

    /// For a start to a volume. The model comes first for each of them, so that
    /// two never wait for each other, and one that waits for its model holds up
    /// no volume.
    pub(super) async fn to_volume(
        &self,
        volume_id: &str,
        model_id: &str,
    ) -> [OwnedRwLockWriteGuard<()>; 2] {
        let model = self.of(StartOf::Model(model_id.to_string()));
        let model = model.write_owned().await;
        let volume = self.of(StartOf::Volume(volume_id.to_string()));
        [model, volume.write_owned().await]
    }
}

/// What became of a cancelled download in the library.
pub(super) enum Withdrawn {
    /// Nothing there uses its files, which go.
    Gone,
    /// The model is in the library, and keeps its files.
    Listed,
    /// A model may use its files, which stay.
    MayBeUsed,
}

fn system_error(error: &PumasError) -> Option<&std::io::Error> {
    match error {
        PumasError::Io { source, .. } => source.as_ref(),
        _ => None,
    }
}

/// Whether the system says that the device under an open file is gone, which
/// it does for good, also when the drive is back at once.
pub(super) fn is_device_gone(error: &std::io::Error) -> bool {
    // ERROR_NOT_READY, ERROR_NO_SUCH_DEVICE, ERROR_FILE_INVALID,
    // ERROR_NO_MEDIA_IN_DRIVE, ERROR_IO_DEVICE and
    // ERROR_DEVICE_NOT_CONNECTED; EIO, ENXIO, ENODEV and ESTALE.
    #[cfg(windows)]
    const GONE: &[i32] = &[21, 433, 1006, 1112, 1117, 1167];
    #[cfg(target_os = "macos")]
    const GONE: &[i32] = &[5, 6, 19, 70];
    #[cfg(not(any(windows, target_os = "macos")))]
    const GONE: &[i32] = &[5, 6, 19, 116];
    error
        .raw_os_error()
        .is_some_and(|code| GONE.contains(&code))
}

/// A Linux filesystem that lost its device also answers that it is read-only.
fn is_read_only(error: &std::io::Error) -> bool {
    cfg!(unix) && error.raw_os_error() == Some(30)
}

/// What a running download to a volume needs besides its open folder.
#[derive(Clone)]
pub(super) struct VolumeTarget {
    pub(super) destination: VolumeDestination,
    pub(super) importer: Arc<ModelImporter>,
    /// The main library, held for the moments in which the model gets there.
    pub(super) main_root: DownloadDestinationRoot,
    pub(super) acquisition: Arc<crate::acquisition::AcquisitionService>,
    pub(super) persistence: Arc<DownloadPersistence>,
    pub(super) downloads: Arc<RwLock<HashMap<String, DownloadState>>>,
    pub(super) waits: Arc<VolumeWaits>,
}

/// The verified files of a download, before the model gets its home.
pub(super) struct Verified {
    pub(super) fresh: FreshDownload,
    pub(super) info: DownloadCompletionInfo,
    pub(super) revision: DownloadRevision,
}

impl VolumeTarget {
    fn library(&self) -> Arc<ModelLibrary> {
        self.importer.library().clone()
    }

    fn folder(&self) -> &str {
        &self.destination.recorded.relative_target
    }

    /// Run `work` on the library in the task's custody, when a job is free.
    async fn with_library<T: Send + 'static>(
        &self,
        context: &TaskContext,
        what: &'static str,
        work: impl FnOnce(&ModelLibrary) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let library = self.library();
        context
            .run_when_free(what, move || {
                // A refusal is an answer, not a failed effect.
                Ok::<_, std::convert::Infallible>(work(&library))
            })
            .await
            .map_err(|error| error.into_pumas_error("A volume download was not observed"))?
            .unwrap_or_else(|never| match never {})
    }

    /// The folder of the download, wherever its drive is now.
    pub(super) async fn open(&self, context: &TaskContext) -> Result<DownloadRecoveryDestination> {
        let destination = self.destination.clone();
        self.with_library(context, "open a download on a volume", move |library| {
            let volume = &destination.volume;
            let root = library.open_volume_downloads(&volume.volume_id)?;
            let opened =
                root.resolve_on_volume(&destination.recorded.relative_target, volume.clone())?;
            if opened.persisted_identity()? != destination.recorded {
                return Err(PumasError::Validation {
                    field: "library_volumes".into(),
                    message: format!(
                        "{} is not the folder this download was started in. Cancel it and start \
                         it again",
                        opened.display_path().display()
                    ),
                });
            }
            Ok(opened)
        })
        .await
    }

    /// The folder of a cancelled download, opened, with the grant of the
    /// volume. The reason when the cancel has to end without them, which leaves
    /// the files on the drive: a cancel that fails would hold up the library.
    pub(super) async fn reach(
        &self,
        context: &TaskContext,
    ) -> std::result::Result<(TaskContext, DownloadDestination), String> {
        let until = tokio::time::Instant::now() + OTHERS_LET_GO;
        loop {
            let folder = match self.open(context).await {
                Ok(folder) => folder,
                Err(error) => {
                    tracing::info!(
                        "Download {} is cancelled without its volume: {error}",
                        context.download_id()
                    );
                    return Err(error.to_string());
                }
            };
            // All downloads to a volume share one grant. That of a drive which
            // was pulled and is back is dead until the last of them lets go.
            match context.with_root_grant(folder.execution_root()).await {
                Ok(held) => return Ok((held, DownloadDestination::Managed(folder))),
                Err(error)
                    if matches!(error, PumasError::DownloadLifecycleClosed)
                        || tokio::time::Instant::now() >= until =>
                {
                    tracing::info!(
                        "Download {} is cancelled without its volume: {error}",
                        context.download_id()
                    );
                    return Err(match error {
                        PumasError::DownloadLifecycleClosed => "Pumas was closed".into(),
                        _ => "another download still uses the drive".into(),
                    });
                }
                Err(_) => tokio::time::sleep(LOOK_AGAIN).await,
            }
        }
    }

    /// The library's grant, shared with other downloads and waited for while
    /// other work has it.
    async fn hold_library(
        &self,
        context: &TaskContext,
        cancelled: &DownloadCancellation,
    ) -> Result<TaskContext> {
        self.wait_for_library(context, || cancelled.is_cancelled())
            .await
    }

    async fn wait_for_library(
        &self,
        context: &TaskContext,
        cancelled: impl Fn() -> bool,
    ) -> Result<TaskContext> {
        loop {
            if cancelled() {
                return Err(PumasError::DownloadCancelled);
            }
            match context.with_root_grant(self.main_root.clone()).await {
                Err(PumasError::DownloadRootBusy) => tokio::time::sleep(LOOK_AGAIN).await,
                held => return held,
            }
        }
    }

    /// The volume's records are read when a drive comes back, which needs the
    /// library. So this is before holding it. A person sees what it waits for,
    /// and can pause or cancel it.
    async fn wait_until_read(
        &self,
        context: &TaskContext,
        cancelled: &DownloadCancellation,
        publications: &Arc<DownloadPublicationOwner>,
    ) -> Result<()> {
        let mut asked: Option<tokio::time::Instant> = None;
        let outcome = loop {
            if cancelled.is_cancelled() {
                break Err(PumasError::DownloadCancelled);
            }
            let paused = self
                .downloads
                .read()
                .await
                .get(context.download_id())
                .is_none_or(|state| state.pause_flag.load(Ordering::Acquire));
            if paused {
                break Err(PumasError::DownloadPaused);
            }
            let ask = asked.is_none_or(|asked| asked.elapsed() >= ASK_AGAIN);
            if ask {
                asked = Some(tokio::time::Instant::now());
            }
            let volume_id = self.destination.volume.volume_id.clone();
            let not_read = self
                .with_library(context, "look at the records of a volume", move |library| {
                    library.volume_is_not_read(&volume_id, ask)
                })
                .await;
            match not_read {
                Ok(None) => break Ok(()),
                Ok(Some(reason)) => {
                    self.show_waiting(context, Some(reason), publications).await;
                }
                Err(error) => break Err(error),
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        };
        self.show_waiting(context, None, publications).await;
        outcome
    }

    async fn show_waiting(
        &self,
        context: &TaskContext,
        reason: Option<String>,
        publications: &Arc<DownloadPublicationOwner>,
    ) {
        {
            let mut downloads = self.downloads.write().await;
            let Some(state) = downloads.get_mut(context.download_id()) else {
                return;
            };
            if !context.is_current_role(TaskRole::Worker) || state.waits_for_volume == reason {
                return;
            }
            state.waits_for_volume = reason;
        }
        publications.publish().await;
    }

    /// How far it is, after settling what a stopped attempt to finish left.
    pub(super) async fn stage(
        &self,
        context: &TaskContext,
        cancelled: &DownloadCancellation,
        publications: &Arc<DownloadPublicationOwner>,
    ) -> Result<VolumeDownloadStage> {
        let volume = self.destination.volume.clone();
        let folder = self.folder().to_string();
        let started = {
            let (volume, folder) = (volume.clone(), folder.clone());
            self.with_library(context, "look at a volume download", move |library| {
                library.volume_download_has_begun_to_finish(&volume, &folder)
            })
            .await?
        };
        if !started {
            return Ok(VolumeDownloadStage::Transferring);
        }
        self.wait_until_read(context, cancelled, publications)
            .await?;
        let grant = self
            .hold_library(context, cancelled)
            .await?
            .held_root_execution_grant()?;
        self.with_library(context, "settle a volume download", move |library| {
            library.volume_download_stage(&volume, &folder, &grant)
        })
        .await
    }

    /// Give the model of a verified download its home. From here on it is not
    /// cancelled any more: it is finished, or goes on from here.
    pub(super) async fn finish(
        &self,
        context: &TaskContext,
        cancel_flag: &DownloadCancellation,
        publications: &Arc<DownloadPublicationOwner>,
        verified: Verified,
    ) -> Result<()> {
        self.wait_until_read(context, cancel_flag, publications)
            .await?;
        if !cancel_flag.claim_completion().await {
            return Err(PumasError::DownloadCancelled);
        }
        let grant = self
            .hold_library(context, cancel_flag)
            .await?
            .held_root_execution_grant()?;
        let Verified {
            fresh,
            mut info,
            revision,
        } = verified;
        let volume = self.destination.volume.clone();
        let folder = self.folder().to_string();
        info.dest_dir = self.library().library_root().join(&volume.model_id);

        let fresh = Arc::new(fresh);
        {
            let (volume, folder) = (volume.clone(), folder.clone());
            let (fresh, grant) = (Arc::clone(&fresh), Arc::clone(&grant));
            self.with_library(context, "place a downloaded model", move |library| {
                library.place_volume_download(&volume, &folder, &fresh, &grant)
            })
            .await?;
        }
        {
            let importer = self.importer.clone();
            let grant = Arc::clone(&grant);
            context
                .run_fallible_async_named("import a model on a volume", move || async move {
                    Ok::<_, std::convert::Infallible>(
                        importer
                            .finalize_downloaded_directory_holding(&info, &revision, Some(grant))
                            .await,
                    )
                })
                .await
                .map_err(|error| error.into_pumas_error("Download import observation failed"))?
                .unwrap_or_else(|never| match never {})?;
        }
        let volume_id = volume.volume_id.clone();
        let model_id = volume.model_id.clone();
        let home = self
            .with_library(
                context,
                "give a downloaded model its home",
                move |library| library.home_volume_download(&volume, &folder, &fresh, &grant),
            )
            .await?;
        match home {
            DownloadedHome::AtHome => {
                tracing::info!(
                    model_id,
                    volume_id,
                    "A downloaded model is at home on its volume"
                );
                Ok(())
            }
            DownloadedHome::Placed(reason) => {
                tracing::warn!(
                    model_id,
                    volume_id,
                    reason,
                    "A downloaded model works from its volume, but has no home there yet"
                );
                Ok(())
            }
            DownloadedHome::Lost(reason) => Err(PumasError::Other(reason)),
        }
    }

    /// End the download in the durable records: its model is in the library.
    pub(super) async fn settle(&self, context: &TaskContext, download_id: &str) -> Result<()> {
        let attempt = self
            .downloads
            .read()
            .await
            .get(download_id)
            .and_then(|state| state.admission.as_ref())
            .map(|admission| admission.attempt_id.clone())
            .ok_or_else(|| PumasError::Config {
                message: "A volume download ends only with its durable admission".into(),
            })?;
        self.acquisition
            .withdraw(
                context,
                crate::acquisition::AcquisitionDemand {
                    consumer: "hf.model".into(),
                    operation: attempt.clone(),
                },
                crate::acquisition::WorkspaceIdentity {
                    root_identity: self.destination.recorded.library_root.clone(),
                    relative_target: self.destination.recorded.relative_target.clone(),
                },
            )
            .await?;
        let persistence = self.persistence.clone();
        let id = download_id.to_string();
        let settled = context
            .run_fallible_blocking_named("settle a volume download", move || {
                persistence.settle_queue_admission(&id, &attempt)
            })
            .await
            .map_err(|error| error.into_pumas_error("Download settlement was not observed"))??;
        if !settled {
            return Err(PumasError::Other(
                "Completed download queue settlement was not confirmed".into(),
            ));
        }
        Ok(())
    }

    /// Show it as completed.
    pub(super) async fn project_completed(
        &self,
        context: &TaskContext,
        download_id: &str,
        publications: &Arc<DownloadPublicationOwner>,
    ) -> Result<()> {
        {
            let mut downloads = self.downloads.write().await;
            if !context.is_current_role(TaskRole::Worker) {
                return Err(PumasError::DownloadCancelled);
            }
            let state = downloads
                .get_mut(download_id)
                .ok_or(PumasError::DownloadCancelled)?;
            state.status = DownloadStatus::Completed;
            state.progress = 1.0;
            state.speed = 0.0;
            state.downloaded_bytes = state.total_bytes.unwrap_or(state.downloaded_bytes);
            state.files_completed = state.files.len();
            state.task_registered = false;
            state.destination = None;
            state.published_model_id = Some(self.destination.volume.model_id.clone());
            state.dest_dir = self
                .library()
                .library_root()
                .join(&self.destination.volume.model_id);
            state.lifecycle_failure_unverified = false;
        }
        publications.publish().await;
        Ok(())
    }

    /// Why the volume cannot be reached, when that is what stopped the
    /// download.
    pub(super) async fn away(
        &self,
        context: &TaskContext,
        download_id: &str,
        error: &PumasError,
    ) -> Option<String> {
        if matches!(
            error,
            PumasError::DownloadPaused
                | PumasError::DownloadCancelled
                | PumasError::HashMismatch { .. }
        ) {
            return None;
        }
        if let PumasError::VolumeRefused {
            code: VolumeRefusalCode::RecordsNotRead | VolumeRefusalCode::VolumeInUse,
            reason,
        } = error
        {
            // It is connected, and read as soon as the library is free, or
            // free when another Pumas closes it.
            return Some(reason.clone());
        }
        let until = tokio::time::Instant::now() + DRIVE_SETTLES;
        loop {
            let volume_id = self.destination.volume.volume_id.clone();
            let away = self
                .with_library(context, "look for a volume", move |library| {
                    Ok(library.volume_is_away(&volume_id))
                })
                .await
                .ok()?;
            if away.is_some() {
                return away;
            }
            if tokio::time::Instant::now() >= until {
                break;
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
        let cause = system_error(error)?;
        let cut_off = is_device_gone(cause)
            || (is_read_only(cause) && {
                let volume_id = self.destination.volume.volume_id.clone();
                self.with_library(context, "test a volume", move |library| {
                    Ok(library.volume_takes_writes(&volume_id))
                })
                .await
                .unwrap_or(false)
            });
        if !cut_off {
            return None;
        }
        // It is back already, but what was open on it stays dead.
        let bytes = self
            .downloads
            .read()
            .await
            .get(download_id)?
            .downloaded_bytes;
        self.waits
            .goes_on_after(download_id, bytes)
            .then(|| format!("its drive was cut off for a moment: {error}"))
    }

    /// Take what a cancelled download left out of the library. `folder` is its
    /// open folder, unless its volume is away.
    pub(super) async fn withdraw(
        &self,
        context: &TaskContext,
        folder: Option<PathBuf>,
    ) -> Result<Withdrawn> {
        let (volume, id) = (self.destination.volume.clone(), self.folder().to_string());
        let (listed, begun) = {
            let (volume, id) = (volume.clone(), id.clone());
            self.with_library(context, "look at a volume download", move |library| {
                Ok((
                    library.lists_volume_download(&volume)?,
                    library.volume_download_has_begun_to_finish(&volume, &id)?,
                ))
            })
            .await?
        };
        if listed {
            return Ok(Withdrawn::Listed);
        }
        // Only a download that began to finish has something in the library.
        if begun {
            let held = self.wait_for_library(context, || false).await?;
            let grant = held.held_root_execution_grant()?;
            let goes = self
                .with_library(context, "withdraw a volume download", move |library| {
                    library.withdraw_volume_download(&volume, &id, folder.as_deref(), &grant)
                })
                .await?;
            if !goes {
                return Ok(Withdrawn::MayBeUsed);
            }
        }
        Ok(Withdrawn::Gone)
    }

    /// Remove the files that a cancelled download finished. Returns why files
    /// stay, when some do.
    pub(super) async fn remove_files(
        &self,
        context: &TaskContext,
        files: Vec<ExpectedFile>,
    ) -> Result<Option<String>> {
        let (volume, id) = (self.destination.volume.clone(), self.folder().to_string());
        let _one_at_a_time = self.waits.removes.lock().await;
        self.with_library(context, "remove the files of a download", move |library| {
            library.remove_download_files(&volume, &id, &files)
        })
        .await
    }

    /// Remove what it had not finished, and its marker. Returns why files stay, when some do. A drive can go at any moment, so
    /// that is no failure of the cancel.
    pub(super) async fn remove_parts(
        &self,
        context: &TaskContext,
        folder: DownloadRecoveryDestination,
        files: Vec<String>,
    ) -> Result<Option<String>> {
        self.with_library(context, "remove the parts of a download", move |_| {
            let mut stays = None;
            for file in &files {
                stays = folder.remove_part(file).err().or(stays);
            }
            stays = folder.remove_marker().err().or(stays);
            Ok(stays.map(|error| format!("an unfinished file could not be removed: {error}")))
        })
        .await
    }

    /// Say that files of a cancelled download stay on its volume, unless its
    /// folder is gone there.
    pub(super) async fn note_files_left(
        &self,
        context: &TaskContext,
        why: Option<String>,
    ) -> Option<String> {
        let (volume, id) = (self.destination.volume.clone(), self.folder().to_string());
        self.with_library(context, "look for files that stay", move |library| {
            Ok(library.note_files_left(&volume, &id, why))
        })
        .await
        .ok()
        .flatten()
    }
}

impl VolumeWaits {
    /// Tell that a download waits now.
    pub(super) fn began(&self) {
        self.began.notify_one();
    }

    fn is_news(&self, download_id: &str, reason: String) -> bool {
        let mut told = self
            .told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        told.insert(download_id.to_string(), reason.clone()) != Some(reason)
    }

    /// Whether a download that was cut off with `bytes` is tried again.
    fn goes_on_after(&self, download_id: &str, bytes: u64) -> bool {
        let mut cut_off = self
            .cut_off_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cut_off
            .insert(download_id.to_string(), bytes)
            .is_none_or(|before| bytes > before)
    }
}

/// How the files in `folder` are now, to see later that nothing wrote them.
pub(super) fn files_seen(
    folder: &std::path::Path,
    files: &[FileToDownload],
) -> BTreeMap<PathBuf, crate::model_library::volumes::homes::Look> {
    files
        .iter()
        .filter_map(|file| {
            let relative = PathBuf::from(&file.filename);
            let seen = crate::model_library::volumes::homes::look(&folder.join(&relative))?;
            Some((relative, seen))
        })
        .collect()
}

impl HuggingFaceClient {
    /// The bytes that a restored download has on its volume. None are counted
    /// while the drive is away.
    pub(super) async fn retained_volume_bytes(
        &self,
        context: &TaskContext,
        destination: &DownloadDestination,
        files: &[String],
    ) -> u64 {
        let Ok(Some(target)) = self.volume_target(destination) else {
            return 0;
        };
        let Ok(folder) = target.open(context).await else {
            return 0;
        };
        let files = files.to_vec();
        target
            .with_library(context, "count the bytes on a volume", move |_| {
                let mut bytes = 0_u64;
                for file in &files {
                    let kept = folder.file_len(file)?.or(folder.part_len(file)?);
                    bytes = bytes.saturating_add(kept.unwrap_or(0));
                }
                Ok(bytes)
            })
            .await
            .unwrap_or(0)
    }

    /// What a download to `destination` needs. `None` for the main drive.
    pub(super) fn volume_target(
        &self,
        destination: &DownloadDestination,
    ) -> Result<Option<VolumeTarget>> {
        let Some(destination) = destination.on_volume() else {
            return Ok(None);
        };
        let missing = |what: &str| PumasError::Config {
            message: format!("A download to a library volume needs {what}"),
        };
        Ok(Some(VolumeTarget {
            destination: destination.clone(),
            importer: self
                .download_importer
                .clone()
                .ok_or_else(|| missing("the model library"))?,
            main_root: self
                .destination_root
                .clone()
                .ok_or_else(|| missing("the library root"))?,
            acquisition: self.acquisition.clone(),
            persistence: self
                .persistence
                .clone()
                .ok_or_else(|| missing("durable download records"))?,
            downloads: self.downloads.clone(),
            waits: self.volume_waits.clone(),
        }))
    }

    /// Go on with the downloads that a drive's return lets go on: the ones
    /// that stopped when it left, and the ones that were just giving their
    /// model its home when Pumas stopped. `true` when one still waits.
    pub(crate) async fn resume_returned_volume_downloads(&self) -> bool {
        let candidates: Vec<(String, VolumeDestination, bool)> = self
            .downloads
            .read()
            .await
            .iter()
            .filter(|(id, state)| {
                matches!(state.status, DownloadStatus::Paused | DownloadStatus::Error)
                    // Not one that a person paused.
                    && !state.pause_flag.load(Ordering::Acquire)
                    && self
                        .download_tasks
                        .peek(id)
                        .is_none_or(|task| task.finished)
            })
            .filter_map(|(id, state)| {
                let volume = state.destination.as_ref()?.on_volume()?.clone();
                let waits = state.waits_for_volume.is_some();
                (waits || (state.error.is_none() && state.restored_failure.is_none()))
                    .then(|| (id.clone(), volume, waits))
            })
            .collect();
        let Some(importer) = self.download_importer.clone() else {
            return false;
        };
        let mut again = false;
        for (download_id, destination, waits) in candidates {
            let library = importer.library().clone();
            let go_on = tokio::task::spawn_blocking(move || {
                let volume = &destination.volume;
                if library.volume_is_away(&volume.volume_id).is_some() {
                    return Ok(false);
                }
                let goes_on = waits
                    || library
                        .volume_download_has_begun_to_finish(
                            volume,
                            &destination.recorded.relative_target,
                        )
                        .unwrap_or(false);
                // Asked before the library is held for it.
                match library.volume_is_open_elsewhere(&volume.volume_id) {
                    Some(reason) if goes_on => Err(reason),
                    _ => Ok(goes_on),
                }
            })
            .await
            .unwrap_or(Ok(false));
            let go_on = match go_on {
                Ok(go_on) => go_on,
                Err(reason) => {
                    again = true;
                    self.note_why_it_waits(&download_id, reason).await;
                    continue;
                }
            };
            if !go_on {
                continue;
            }
            match self.try_resume_by_itself(&download_id).await {
                Ok(true) => tracing::info!(download_id, "A download goes on: its volume is back"),
                Ok(false) => {}
                Err(PumasError::DownloadRootBusy | PumasError::LibraryRootHeld { .. }) => {
                    again = true;
                }
                Err(error) if !waits => {
                    if self.volume_waits.is_news(&download_id, error.to_string()) {
                        tracing::warn!(download_id, %error, "A download could not be finished");
                    }
                }
                Err(error) => {
                    self.note_why_it_waits(&download_id, error.to_string())
                        .await;
                }
            }
        }
        // One that waits may not have ended its run yet.
        again
            || self
                .downloads
                .read()
                .await
                .values()
                .any(|state| state.goes_on_with_volume().is_some())
    }

    /// Resume a paused or errored download from its `.part` file.
    ///
    /// While other library work holds the library root, this waits up to
    /// about 20 seconds for it, then fails with
    /// [`PumasError::LibraryRootHeld`] naming the holder. A download that is
    /// not known while the library root is busy, or whose destination is on
    /// another library volume whose root is busy, still fails at once with
    /// [`PumasError::DownloadRootBusy`]. One to a volume that another Pumas
    /// has open by itself is resumed when that one is closed, and says so
    /// until then.
    pub async fn resume_download(&self, download_id: &str) -> Result<bool> {
        match self.try_resume_download(download_id).await {
            Err(PumasError::VolumeRefused {
                code: VolumeRefusalCode::VolumeInUse,
                reason,
            }) if self.wait_until_free(download_id, &reason).await => Ok(true),
            answer => answer,
        }
    }

    /// Have a download that a person resumes go on when its volume is free.
    /// `false` when it is not one that can.
    async fn wait_until_free(&self, download_id: &str, reason: &str) -> bool {
        {
            let mut downloads = self.downloads.write().await;
            let Some(state) = downloads.get_mut(download_id).filter(|state| {
                matches!(state.status, DownloadStatus::Paused | DownloadStatus::Error)
                    && !state.task_registered
                    && state
                        .destination
                        .as_ref()
                        .is_some_and(|destination| destination.on_volume().is_some())
            }) else {
                return false;
            };
            state.status = DownloadStatus::Paused;
            state.error = None;
            state.pause_flag.store(false, Ordering::Release);
            state.waits_for_volume = Some(reason.to_string());
        }
        self.volume_waits.began();
        self.download_publications.publish().await;
        true
    }

    /// Say why a download still waits although its volume is connected.
    async fn note_why_it_waits(&self, download_id: &str, reason: String) {
        {
            let mut downloads = self.downloads.write().await;
            let Some(state) = downloads.get_mut(download_id) else {
                return;
            };
            let rests = matches!(state.status, DownloadStatus::Paused | DownloadStatus::Error)
                && !state.task_registered
                && !state.pause_flag.load(Ordering::Acquire);
            // One that failed for another reason, or whose cancel did, since.
            let failed = state.waits_for_volume.is_none()
                && (state.error.is_some() || state.restored_failure.is_some());
            if !rests || failed || state.waits_for_volume.as_ref() == Some(&reason) {
                return;
            }
            tracing::warn!(
                download_id,
                reason,
                "A download could not go on with its volume"
            );
            state.waits_for_volume = Some(reason);
        }
        self.download_publications.publish().await;
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn waits_for_volume(&self, download_id: &str) -> bool {
        let downloads = self.downloads.read().await;
        downloads
            .get(download_id)
            .is_some_and(|state| state.waits_for_volume.is_some())
    }

    /// Go on with waiting downloads whenever their drive is back, until the
    /// library is dropped.
    pub(crate) async fn keep_volume_downloads(&self, library: Arc<ModelLibrary>) {
        let mut looked = library.volumes_looked_at();
        drop(library);
        let mut again = false;
        loop {
            tokio::select! {
                changed = looked.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = self.volume_waits.began.notified() => {}
                () = tokio::time::sleep(TRY_WAITING), if again => {}
            }
            again = self.resume_returned_volume_downloads().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_that_is_cut_off_is_tried_again_only_with_more_bytes() {
        let io = std::io::Error::from_raw_os_error;
        #[cfg(windows)]
        let (gone, full) = (1167, 112);
        #[cfg(not(windows))]
        let (gone, full) = (5, 28);
        assert!(is_device_gone(&io(gone)));
        assert!(!is_device_gone(&io(full)));
        #[cfg(unix)]
        assert!(is_read_only(&io(30)) && !is_device_gone(&io(30)));

        let waits = VolumeWaits::default();
        assert!(waits.goes_on_after("one", 0));
        assert!(!waits.goes_on_after("one", 0));
        assert!(waits.goes_on_after("one", 10));
        assert!(!waits.goes_on_after("one", 10));
        assert!(waits.goes_on_after("other", 10));
    }
}
