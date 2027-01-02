//! Explicit native S3-to-model composition. Source access is ephemeral; the
//! acquisition consumer and model importer retain custody and publication authority.
#![allow(
    clippy::result_large_err,
    reason = "`S3ModelImportError` is public: boxing `Drain::published_result` would break callers, and each import returns it at most once"
)]
use super::s3_leftovers::{S3OperationGuard, S3OperationUse};
use crate::{
    acquisition::{
        AcquisitionConsumer, AcquisitionDemand, AcquisitionHost, AcquisitionRetryPolicy,
        AcquisitionS3ManifestRequest, AcquisitionWorkspace, HttpAttemptHost, S3Authentication,
        S3ConditionalManifestEntry, S3Credentials, S3ManifestEntry, S3PrefixError, S3Reader,
        S3ReaderConfig, S3ReaderError, S3ReaderOptions, S3RefusalReason, Sha256Evidence,
    },
    model_library::{
        DownloadHints, DownloadRecoveryDestination, ModelImportResult, ModelImportSpec,
        ModelImporter, StagedDownloadSpec,
    },
    PumasApi, PumasError,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{watch, Notify};

const PENDING: u8 = 0;
const ACTIVE: u8 = 1;
const CANCELLED: u8 = 2;
const FINALIZING: u8 = 3;
const FINISHED: u8 = 4;
pub(super) const CONSUMER: &str = "model.s3.workflow";

/// Explicit native request with no Debug or serialization implementation.
/// Caller-owned workspace authority is required.
/// `operation_id` must be retained for the same logical attempt; uncertain work
/// must be reconciled through the existing consumer, never assigned a new ID to replay.
pub struct S3ModelImportRequest {
    pub operation_id: uuid::Uuid,
    pub source: S3ReaderConfig,
    pub credentials: Option<S3Credentials>,
    pub entries: Vec<S3ManifestEntry>,
    /// Exact logical primary weight path and model metadata, not a source URL.
    pub import: ModelImportSpec,
    pub workspace: AcquisitionWorkspace,
    pub retry: AcquisitionRetryPolicy,
}

/// Opt-in single-object request for a non-versioned general-purpose bucket.
/// The exact object requires HEAD size, a strong quoted HTTP ETag (W/ is
/// refused), and whole-file SHA-256. Weak revision strength classifies mutable
/// provenance, not the HTTP validator; ETag/size alone never prove integrity.
/// These authorize byte acquisition, not model execution or package completeness.
/// This does not admit conditional bundles or prefix discovery. Like the versioned
/// request, credentials are ephemeral and the caller holds workspace custody.
pub struct S3ConditionalModelImportRequest {
    pub operation_id: uuid::Uuid,
    pub source: S3ReaderConfig,
    pub credentials: Option<S3Credentials>,
    pub source_key: String,
    pub expected_sha256: Sha256Evidence,
    /// Exact logical path of the single selected model file and model metadata.
    pub import: ModelImportSpec,
    pub workspace: AcquisitionWorkspace,
    pub retry: AcquisitionRetryPolicy,
}

/// Authored complete non-versioned file set. Strong per-object ETags and sizes
/// must match HEAD; every file requires full SHA-256 before model qualification.
/// This grants no atomic bucket snapshot or model execution authority.
/// Credentials are ephemeral; the caller retains exact workspace/operation custody.
pub struct S3ConditionalBundleModelImportRequest {
    pub operation_id: uuid::Uuid,
    pub source: S3ReaderConfig,
    pub credentials: Option<S3Credentials>,
    pub entries: Vec<S3ConditionalManifestEntry>,
    /// Exact selected primary weight path plus existing import policy/metadata.
    pub import: ModelImportSpec,
    pub workspace: AcquisitionWorkspace,
    pub retry: AcquisitionRetryPolicy,
}

enum SelectionMode {
    Versioned,
    ConditionalObject(ConditionalObject),
    ConditionalManifest(Vec<S3ConditionalManifestEntry>),
}

struct ConditionalObject {
    source_key: String,
    expected_sha256: Sha256Evidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3ModelImportPhase {
    Pending,
    Selecting,
    Acquiring,
    Cancelling,
    Finalizing,
    Completed,
    Cancelled,
    Failed,
    /// The caller dropped its result waiter; owned effects may still need drainage.
    Interrupted,
}

/// Safe observation, with no endpoints, object keys, credentials or error text.
/// Bytes are the existing host's observation for the current file, not aggregate
/// file-set progress; they may reset between files/retries and are not verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3ModelImportProgress {
    pub phase: S3ModelImportPhase,
    pub downloaded_for_current_file: u64,
}

/// Safe complete-set observation. File indices follow the selected manifest's
/// logical-path order. Current bytes can reset on retries; acquired staging bytes
/// are separate from complete-set verification and publication success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3ModelBundleProgress {
    pub phase: S3ModelImportPhase,
    pub file_index: Option<usize>,
    pub files_total: usize,
    pub files_acquired: usize,
    pub bytes_acquired: u64,
    pub downloaded_for_current_file: u64,
    pub total_expected_bytes: Option<u64>,
}

struct ControlState {
    gate: AtomicU8,
    cancelled: Notify,
    progress: watch::Sender<S3ModelImportProgress>,
    bundle_progress: watch::Sender<S3ModelBundleProgress>,
}

/// One operation's cancellation latch and coalesced live progress. Cloning keeps
/// that same operation's control. Disconnecting an observer does not cancel work.
#[derive(Clone)]
pub struct S3ModelImportControl(Arc<ControlState>);

impl Default for S3ModelImportControl {
    fn default() -> Self {
        Self::new()
    }
}
impl S3ModelImportControl {
    pub fn new() -> Self {
        let (progress, _) = watch::channel(S3ModelImportProgress {
            phase: S3ModelImportPhase::Pending,
            downloaded_for_current_file: 0,
        });
        let (bundle_progress, _) = watch::channel(S3ModelBundleProgress {
            phase: S3ModelImportPhase::Pending,
            file_index: None,
            files_total: 0,
            files_acquired: 0,
            bytes_acquired: 0,
            downloaded_for_current_file: 0,
            total_expected_bytes: None,
        });
        Self(Arc::new(ControlState {
            gate: AtomicU8::new(PENDING),
            cancelled: Notify::new(),
            progress,
            bundle_progress,
        }))
    }
    pub fn subscribe(&self) -> watch::Receiver<S3ModelImportProgress> {
        self.0.progress.subscribe()
    }
    /// Aggregate staging observations for the same owned operation. Existing
    /// current-file subscribers and request/receipt formats remain unchanged.
    pub fn subscribe_bundle(&self) -> watch::Receiver<S3ModelBundleProgress> {
        self.0.bundle_progress.subscribe()
    }
    /// Returns true only if cancellation won before finalization. Once finalization
    /// starts, cancellation is refused and the receipt/publication pipeline settles.
    /// A true return is a request acknowledgement, not proof that effects stopped.
    pub fn cancel(&self) -> bool {
        let mut current = self.0.gate.load(Ordering::SeqCst);
        loop {
            if current != PENDING && current != ACTIVE {
                return false;
            }
            match self.0.gate.compare_exchange(
                current,
                CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    self.phase(if current == PENDING {
                        S3ModelImportPhase::Cancelled
                    } else {
                        S3ModelImportPhase::Cancelling
                    });
                    self.0.cancelled.notify_waiters();
                    return true;
                }
                Err(next) => current = next,
            }
        }
    }
    /// Cancellation is closed and the files are being added to the library.
    pub(super) fn is_finalizing(&self) -> bool {
        self.0.gate.load(Ordering::SeqCst) == FINALIZING
    }
    fn is_cancelled(&self) -> bool {
        self.0.gate.load(Ordering::SeqCst) == CANCELLED
    }
    fn phase(&self, phase: S3ModelImportPhase) {
        self.0.progress.send_modify(|progress| {
            // A delayed stage/cancellation notification cannot replace a newer
            // terminal observation. The gate owns cancellation admission.
            let gate = self.0.gate.load(Ordering::SeqCst);
            let valid = match phase {
                S3ModelImportPhase::Pending => gate == PENDING,
                S3ModelImportPhase::Selecting | S3ModelImportPhase::Acquiring => gate == ACTIVE,
                S3ModelImportPhase::Cancelling => gate == CANCELLED,
                S3ModelImportPhase::Finalizing => gate == FINALIZING,
                S3ModelImportPhase::Cancelled => gate == CANCELLED || gate == FINISHED,
                S3ModelImportPhase::Completed
                | S3ModelImportPhase::Failed
                | S3ModelImportPhase::Interrupted => gate == FINISHED,
            };
            if valid {
                progress.phase = phase;
                self.0
                    .bundle_progress
                    .send_modify(|bundle| bundle.phase = phase);
            }
        });
    }
    async fn wait_for_cancel(&self) {
        loop {
            let waiting = self.0.cancelled.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            waiting.await;
        }
    }
    fn begin_finalization(&self) -> crate::Result<()> {
        self.0
            .gate
            .compare_exchange(ACTIVE, FINALIZING, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| PumasError::DownloadCancelled)?;
        self.phase(S3ModelImportPhase::Finalizing);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum S3ModelImportError {
    #[error(transparent)]
    Source(#[from] S3ReaderError),
    #[error(transparent)]
    Operation(#[from] PumasError),
    #[error("S3 model workflow could not drain its owned consumer scope")]
    Drain {
        #[source]
        source: PumasError,
        operation_error: Option<Box<S3ModelImportError>>,
        /// A published result may exist even though scope drainage failed.
        published_result: Option<ModelImportResult>,
    },
}

struct ProgressGuard {
    control: S3ModelImportControl,
    complete: bool,
}
impl ProgressGuard {
    fn finish(&mut self, result: &std::result::Result<ModelImportResult, S3ModelImportError>) {
        self.control.0.gate.store(FINISHED, Ordering::SeqCst);
        self.control.phase(match result {
            Ok(_) => S3ModelImportPhase::Completed,
            Err(S3ModelImportError::Operation(PumasError::DownloadCancelled)) => {
                S3ModelImportPhase::Cancelled
            }
            Err(_) => S3ModelImportPhase::Failed,
        });
        self.complete = true;
    }
}
impl Drop for ProgressGuard {
    fn drop(&mut self) {
        if !self.complete {
            self.control.0.gate.store(FINISHED, Ordering::SeqCst);
            self.control.phase(S3ModelImportPhase::Interrupted);
        }
    }
}
/// Holds an import's operation against a discard until nothing of the import
/// runs any more. A caller can drop the import while an effect of it, such as
/// the copy into the library, still runs in the consumer's scope; the operation
/// is then released once that scope has drained.
struct RunningImport {
    operation: Arc<S3OperationGuard>,
    consumer: Option<Arc<AcquisitionConsumer>>,
}
impl Drop for RunningImport {
    fn drop(&mut self) {
        let Some(consumer) = self.consumer.take() else {
            return;
        };
        let operation = self.operation.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = consumer.shutdown().await {
                    tracing::warn!("A dropped S3 import did not end cleanly: {error}");
                }
                drop(operation);
            });
        }
    }
}
struct Host(S3ModelImportControl);
#[async_trait::async_trait]
impl HttpAttemptHost for Host {
    async fn pause_requested(&self) {
        self.0.wait_for_cancel().await;
    }
    fn pause_requested_now(&self) -> bool {
        false
    }
    fn cancel_requested(&self) -> bool {
        self.0.is_cancelled()
    }
    async fn record_progress(&mut self, bytes: u64) -> crate::Result<()> {
        self.0
             .0
            .progress
            .send_modify(|progress| progress.downloaded_for_current_file = bytes);
        self.0
             .0
            .bundle_progress
            .send_modify(|progress| progress.downloaded_for_current_file = bytes);
        Ok(())
    }
}
#[async_trait::async_trait]
impl AcquisitionHost for Host {
    fn file_started(&mut self, index: usize) {
        self.0
             .0
            .progress
            .send_modify(|progress| progress.downloaded_for_current_file = 0);
        self.0 .0.bundle_progress.send_modify(|progress| {
            progress.file_index = Some(index);
            progress.downloaded_for_current_file = 0;
        });
    }
    fn file_acquired(&mut self, index: usize, bytes: u64) {
        self.0 .0.bundle_progress.send_modify(|progress| {
            if progress.file_index == Some(index) {
                // Selection's shared manifest validator rejects total overflow;
                // acquired bytes must match those selected sizes.
                progress.bytes_acquired += bytes;
                progress.files_acquired += 1;
                progress.file_index = None;
                progress.downloaded_for_current_file = 0;
            }
        });
    }
    async fn retry(&mut self, _: u32, _: Option<Duration>, _: Option<&str>) -> crate::Result<()> {
        Ok(())
    }
}

impl PumasApi {
    /// Hold the operation for as long as its import runs, so nothing discards
    /// its files meanwhile.
    fn enter_s3_import(
        &self,
        operation: uuid::Uuid,
        control: &S3ModelImportControl,
    ) -> crate::Result<RunningImport> {
        self.acquisition()
            .s3_operations()
            .enter(operation, S3OperationUse::Import(control.clone()))
            .map(|operation| RunningImport {
                operation: Arc::new(operation),
                consumer: None,
            })
            .map_err(|current| PumasError::Validation {
                field: "s3.operation_id".into(),
                message: match current {
                    S3OperationUse::Import(_) => "This S3 import is already running".into(),
                    S3OperationUse::Discard => "This S3 import is being discarded".into(),
                },
            })
    }

    /// Resolve explicit immutable S3 pins, acquire/verify the complete set, and
    /// publish a package qualified by the shared model importer. No prefix
    /// discovery, account setup, credential storage, implicit workspace or RPC is
    /// created. Success follows the existing consumer receipt's durable settlement.
    ///
    /// Cancellation is accepted during selection/transfer/verification. Finalization
    /// closes that admission before receipt issuance and runs to an owned result.
    /// Cancellation or error can retain staged/Using work; callers must use existing
    /// recovery custody. Dropping the waiter is interruption, not completion proof;
    /// shared acquisition shutdown drains its registered effects.
    pub async fn import_s3_model(
        &self,
        request: S3ModelImportRequest,
        control: S3ModelImportControl,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        self.import_s3_model_mode(request, SelectionMode::Versioned, control)
            .await
    }

    /// Acquire a digest-bound conditional single object and qualify it through
    /// the same shared importer, cancellation gate and durable publication path.
    /// Missing or HTTP weak (W/) validators and incomplete model packages fail.
    /// Mutable provenance remains Weak despite a strong HTTP ETag; the mandatory
    /// whole-file digest supplies content integrity. VersionId
    /// callers retain their immutable selection contract.
    pub async fn import_s3_conditional_model(
        &self,
        request: S3ConditionalModelImportRequest,
        control: S3ModelImportControl,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        let conditional = ConditionalObject {
            source_key: request.source_key,
            expected_sha256: request.expected_sha256,
        };
        let request = S3ModelImportRequest {
            operation_id: request.operation_id,
            source: request.source,
            credentials: request.credentials,
            entries: Vec::new(),
            import: request.import,
            workspace: request.workspace,
            retry: request.retry,
        };
        self.import_s3_model_mode(
            request,
            SelectionMode::ConditionalObject(conditional),
            control,
        )
        .await
    }

    /// Acquire every member of a caller-authored conditional manifest, then use
    /// the existing complete-package validator, receipt and atomic copy publisher.
    /// Any failed HEAD or inconsistent response refuses the entire selection.
    pub async fn import_s3_conditional_bundle(
        &self,
        request: S3ConditionalBundleModelImportRequest,
        control: S3ModelImportControl,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        let mode = SelectionMode::ConditionalManifest(request.entries);
        let request = S3ModelImportRequest {
            operation_id: request.operation_id,
            source: request.source,
            credentials: request.credentials,
            entries: Vec::new(),
            import: request.import,
            workspace: request.workspace,
            retry: request.retry,
        };
        self.import_s3_model_mode(request, mode, control).await
    }

    async fn import_s3_model_mode(
        &self,
        request: S3ModelImportRequest,
        mode: SelectionMode,
        control: S3ModelImportControl,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        match control
            .0
            .gate
            .compare_exchange(PENDING, ACTIVE, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => {}
            Err(CANCELLED) => return Err(PumasError::DownloadCancelled.into()),
            Err(_) => {
                return Err(PumasError::Validation {
                    field: "s3.model.control".into(),
                    message: "S3 model control already belongs to an operation".into(),
                }
                .into())
            }
        }
        let mut progress = ProgressGuard {
            control: control.clone(),
            complete: false,
        };
        let mut running = match self.enter_s3_import(request.operation_id, &control) {
            Ok(running) => running,
            Err(error) => {
                let result = Err(error.into());
                progress.finish(&result);
                return result;
            }
        };
        let result = self
            .import_s3_model_owned(request, mode, control, &mut running)
            .await;
        progress.finish(&result);
        result
    }

    async fn import_s3_model_owned(
        &self,
        request: S3ModelImportRequest,
        mode: SelectionMode,
        control: S3ModelImportControl,
        running: &mut RunningImport,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        if let SelectionMode::ConditionalManifest(entries) = &mode {
            S3ConditionalManifestEntry::require_bounded_set(entries.len())?;
        }
        let paths: Vec<_> = match &mode {
            SelectionMode::Versioned => request
                .entries
                .iter()
                .map(|entry| entry.logical_path.as_str())
                .collect(),
            SelectionMode::ConditionalObject(_) => vec![request.import.path.as_str()],
            SelectionMode::ConditionalManifest(entries) => entries
                .iter()
                .map(|entry| entry.logical_path.as_str())
                .collect(),
        };
        ModelImporter::validate_acquired_payload_paths(&paths)?;
        if !paths.contains(&request.import.path.as_str()) {
            return Err(PumasError::Validation {
                field: "s3.model.primary".into(),
                message: "The import spec must name the exact selected primary weight logical path"
                    .into(),
            }
            .into());
        }
        let consumer = Arc::new(self.acquisition().open_consumer(CONSUMER)?);
        running.consumer = Some(consumer.clone());
        let result = async {
            let reader = match request.credentials {
                Some(credentials) => S3Reader::new_authenticated(request.source, credentials)?,
                None => S3Reader::new(request.source)?,
            };
            let demand = AcquisitionDemand {
                consumer: CONSUMER.into(),
                operation: request.operation_id.to_string(),
            };
            control.phase(S3ModelImportPhase::Selecting);
            let selection = match mode {
                SelectionMode::ConditionalObject(object) => {
                    consumer
                        .resolve_s3_conditional(
                            reader,
                            (
                                object.source_key,
                                request.import.path.clone(),
                                object.expected_sha256,
                            ),
                            &demand,
                            &request.retry,
                            Box::new(Host(control.clone())),
                        )
                        .await??
                }
                SelectionMode::ConditionalManifest(entries) => {
                    consumer
                        .resolve_s3_conditional_manifest(
                            reader,
                            entries,
                            &demand,
                            &request.retry,
                            Box::new(Host(control.clone())),
                        )
                        .await??
                }
                SelectionMode::Versioned => {
                    consumer
                        .resolve_s3_manifest(
                            reader,
                            request.entries,
                            &demand,
                            &request.retry,
                            Box::new(Host(control.clone())),
                        )
                        .await??
                }
            };
            if control.is_cancelled() {
                return Err(PumasError::DownloadCancelled.into());
            }
            control.0.bundle_progress.send_modify(|progress| {
                progress.files_total = selection.manifest().files().len();
                progress.total_expected_bytes = selection
                    .manifest()
                    .files()
                    .iter()
                    .try_fold(0_u64, |sum, file| sum.checked_add(file.expected_size()?));
            });
            control.phase(S3ModelImportPhase::Acquiring);
            let spec = request.import;
            let prepared_spec = spec.clone();
            let importer = self.primary().model_importer.clone();
            consumer
                .acquire_s3_manifest(
                    AcquisitionS3ManifestRequest {
                        demand,
                        selection,
                        workspace: request.workspace,
                        retry: request.retry,
                    },
                    Box::new(Host(control.clone())),
                    move |acquired| async move {
                        control.begin_finalization()?;
                        Ok((acquired, serde_json::to_value(prepared_spec)?))
                    },
                    move |acquired, receipt| async move {
                        importer
                            .import_acquired_model(&acquired, &receipt, &spec)
                            .await
                    },
                )
                .await
                .map_err(S3ModelImportError::Operation)
        }
        .await;
        let drained = consumer.shutdown().await;
        running.consumer = None;
        match drained {
            Ok(()) => result,
            Err(source) => {
                let (published_result, operation_error) = match result {
                    Ok(value) => (Some(value), None),
                    Err(error) => (None, Some(Box::new(error))),
                };
                Err(S3ModelImportError::Drain {
                    source,
                    published_result,
                    operation_error,
                })
            }
        }
    }
}

/// Import the model found under an `s3://bucket/prefix`. The layout (GGUF,
/// safetensors, diffusers or ONNX) and primary weight file are detected from the
/// listed names and the package's own declarations unless `primary` names one.
/// Objects are pinned by strong ETag (and VersionId on versioned buckets) and
/// read with If-Match; files without a stored SHA-256 checksum are verified by
/// the SHA-256 computed at custody. Credentials are never persisted.
///
/// The files are acquired into a library-private stage named for
/// `operation_id` (a retry of the same operation resumes in it), published as
/// the model directory and finalized by the same in-place download
/// finalization a Hugging Face download uses. Classification and metadata
/// come from the files and the package's own declarations; there is no remote
/// model card, so none is recorded.
pub struct S3PrefixModelImportRequest {
    pub operation_id: uuid::Uuid,
    pub source: S3ReaderConfig,
    pub options: S3ReaderOptions,
    /// Raw key prefix. Without a trailing `/` it names a directory, or one
    /// exact object when a key equals it.
    pub prefix: String,
    /// Optional logical path (relative to the prefix) of the primary weight.
    pub primary: Option<String>,
    pub family: String,
    pub official_name: String,
    pub tags: Option<Vec<String>>,
    /// Optional model-type hint (`llm`, `embedding`, ...), taken the way a
    /// Hugging Face download takes its `model_type`: a medium signal that file
    /// facts outrank, kept in the record as the requested type.
    pub model_type: Option<String>,
    /// Optional task hint, a Hugging Face `pipeline_tag` such as
    /// `feature-extraction`. A task the package's own model card declares
    /// outranks it, as the Hub's tag outranks a download's requested one.
    pub pipeline_tag: Option<String>,
    /// `None` derives the budget from the largest selected object: ten minutes
    /// plus one second per 256 KiB, and five attempts plus one per GiB. Each
    /// attempt resumes from the bytes already written.
    pub retry: Option<AcquisitionRetryPolicy>,
    /// When the source was built with [`S3ReaderConfig::aws`], retry selection
    /// once in the region named by a wrong-region refusal.
    pub follow_aws_region: bool,
}

const SELECTION_RETRY: Duration = Duration::from_secs(600);

/// Budget for one selection: generous enough for slow links, bounded so a
/// stalled transfer still terminates. See [`S3PrefixModelImportRequest::retry`].
pub fn derived_s3_retry_policy(largest_object_bytes: u64) -> AcquisitionRetryPolicy {
    const FLOOR_BYTES_PER_SECOND: u64 = 256 * 1024;
    AcquisitionRetryPolicy {
        attempts: Some(
            5_u32.saturating_add(u32::try_from(largest_object_bytes >> 30).unwrap_or(u32::MAX)),
        ),
        elapsed: SELECTION_RETRY
            + Duration::from_secs(largest_object_bytes / FLOOR_BYTES_PER_SECOND),
        backoff: crate::network::RetryConfig::default(),
    }
}

/// Reader construction can wait on credential providers (SSO, IMDS, STS);
/// cancellation drops that lookup instead of waiting for its timeout.
async fn connect_cancellable(
    control: &S3ModelImportControl,
    config: S3ReaderConfig,
    options: S3ReaderOptions,
) -> std::result::Result<S3Reader, S3ModelImportError> {
    tokio::select! {
        biased;
        _ = control.wait_for_cancel() => Err(PumasError::DownloadCancelled.into()),
        reader = S3Reader::connect(config, options) => Ok(reader?),
    }
}

fn clone_authentication(authentication: &S3Authentication) -> S3Authentication {
    match authentication {
        S3Authentication::Anonymous => S3Authentication::Anonymous,
        S3Authentication::Explicit(credentials) => {
            S3Authentication::Explicit(credentials.duplicate())
        }
        S3Authentication::DefaultChain => S3Authentication::DefaultChain,
        S3Authentication::Profile(name) => S3Authentication::Profile(name.clone()),
    }
}

impl PumasApi {
    /// See [`S3PrefixModelImportRequest`]. Cancellation, finalization, progress
    /// and receipt-bound publication follow [`PumasApi::import_s3_model`].
    pub async fn import_s3_prefix_model(
        &self,
        request: S3PrefixModelImportRequest,
        control: S3ModelImportControl,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        match control
            .0
            .gate
            .compare_exchange(PENDING, ACTIVE, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => {}
            Err(CANCELLED) => return Err(PumasError::DownloadCancelled.into()),
            Err(_) => {
                return Err(PumasError::Validation {
                    field: "s3.model.control".into(),
                    message: "S3 model control already belongs to an operation".into(),
                }
                .into())
            }
        }
        let mut progress = ProgressGuard {
            control: control.clone(),
            complete: false,
        };
        let mut running = match self.enter_s3_import(request.operation_id, &control) {
            Ok(running) => running,
            Err(error) => {
                let result = Err(error.into());
                progress.finish(&result);
                return result;
            }
        };
        let consumer = match self.acquisition().open_consumer(CONSUMER) {
            Ok(consumer) => Arc::new(consumer),
            Err(error) => {
                let result = Err(error.into());
                progress.finish(&result);
                return result;
            }
        };
        running.consumer = Some(consumer.clone());
        let result = self
            .import_s3_prefix_model_owned(&consumer, request, control, &running.operation)
            .await;
        let drained = consumer.shutdown().await;
        running.consumer = None;
        let result = match drained {
            Ok(()) => result,
            Err(source) => {
                let (published_result, operation_error) = match result {
                    Ok(value) => (Some(value), None),
                    Err(error) => (None, Some(Box::new(error))),
                };
                Err(S3ModelImportError::Drain {
                    source,
                    published_result,
                    operation_error,
                })
            }
        };
        progress.finish(&result);
        result
    }

    async fn import_s3_prefix_model_owned(
        &self,
        consumer: &AcquisitionConsumer,
        request: S3PrefixModelImportRequest,
        control: S3ModelImportControl,
        operation: &Arc<S3OperationGuard>,
    ) -> std::result::Result<ModelImportResult, S3ModelImportError> {
        let demand = AcquisitionDemand {
            consumer: CONSUMER.into(),
            operation: request.operation_id.to_string(),
        };
        let selection_retry = AcquisitionRetryPolicy {
            attempts: Some(1),
            elapsed: SELECTION_RETRY,
            backoff: crate::network::RetryConfig::default(),
        };
        let S3ReaderConfig {
            endpoint,
            region,
            bucket,
            addressing,
            allow_http,
            operation_timeout,
        } = request.source;
        let source_uri = if request.follow_aws_region {
            format!("s3://{bucket}/{}", request.prefix)
        } else {
            format!(
                "{}/{bucket}/{}",
                endpoint.trim_end_matches('/'),
                request.prefix
            )
        };
        let hints = DownloadHints::new(request.model_type.clone(), request.pipeline_tag.clone());
        let importer = self.primary().model_importer.clone();
        // A retry after the transfer finished but finalization failed resumes
        // at finalization: the adopted files are still in the operation's stage.
        if let Some(file_sha256) = consumer.adopted_files(&demand)? {
            let stage = importer
                .open_acquisition_stage(prefix_stage_name(&demand.operation), false)
                .await?
                .ok_or_else(|| PumasError::Validation {
                    field: "s3.retained_work".into(),
                    message: "This import's files were already published; check the library for the model".into(),
                })?;
            control.begin_finalization()?;
            return finalize_stage(
                importer,
                operation.clone(),
                stage,
                StagedDownloadSpec {
                    official_name: request.official_name,
                    family: request.family,
                    source_uri,
                    file_sha256,
                    hints,
                },
            )
            .await;
        }
        control.phase(S3ModelImportPhase::Selecting);
        let fallback_auth = clone_authentication(&request.options.authentication);
        let parallelism = request.options.parallelism;
        let reader = connect_cancellable(
            &control,
            S3ReaderConfig {
                endpoint: endpoint.clone(),
                region: region.clone(),
                bucket: bucket.clone(),
                addressing,
                allow_http,
                operation_timeout,
            },
            request.options,
        )
        .await?;
        let mut selected = consumer
            .resolve_s3_prefix_model(
                reader,
                request.prefix.clone(),
                request.primary.clone(),
                &demand,
                &selection_retry,
                Box::new(Host(control.clone())),
            )
            .await?;
        if let Err(S3PrefixError::Reader(S3ReaderError::Refused(S3RefusalReason::WrongRegion {
            region: Some(actual),
        }))) = &selected
        {
            if request.follow_aws_region && *actual != region {
                let reader = connect_cancellable(
                    &control,
                    S3ReaderConfig::aws(actual, &bucket, operation_timeout),
                    S3ReaderOptions {
                        authentication: fallback_auth,
                        parallelism,
                    },
                )
                .await?;
                selected = consumer
                    .resolve_s3_prefix_model(
                        reader,
                        request.prefix.clone(),
                        request.primary.clone(),
                        &demand,
                        &selection_retry,
                        Box::new(Host(control.clone())),
                    )
                    .await?;
            }
        }
        let selected = selected.map_err(|error| match error {
            S3PrefixError::Reader(error) => S3ModelImportError::Source(error),
            S3PrefixError::Incomplete(_) => {
                S3ModelImportError::Source(S3ReaderError::Configuration(
                    "the prefix holds more objects than one listing may enumerate; narrow the prefix",
                ))
            }
        })?;
        if control.is_cancelled() {
            return Err(PumasError::DownloadCancelled.into());
        }
        let paths: Vec<&str> = selected
            .manifest()
            .files()
            .iter()
            .map(|file| file.logical_path())
            .collect();
        ModelImporter::validate_acquired_payload_paths(&paths)?;
        let largest = selected
            .manifest()
            .files()
            .iter()
            .filter_map(|file| file.expected_size())
            .max()
            .unwrap_or(0);
        let retry = request
            .retry
            .unwrap_or_else(|| derived_s3_retry_policy(largest));
        let selection = selected.into_selection();
        control.0.bundle_progress.send_modify(|progress| {
            progress.files_total = selection.manifest().files().len();
            progress.total_expected_bytes = selection
                .manifest()
                .files()
                .iter()
                .try_fold(0_u64, |sum, file| sum.checked_add(file.expected_size()?));
        });
        let stage = importer
            .open_acquisition_stage(prefix_stage_name(&demand.operation), true)
            .await?
            .ok_or_else(|| PumasError::Other("S3 acquisition stage was not created".into()))?;
        let workspace = stage.acquisition_workspace(Arc::new(()))?;
        control.phase(S3ModelImportPhase::Acquiring);
        let payload = serde_json::json!({ "source": source_uri, "files": paths_owned(&selection) });
        let finalizing = control.clone();
        let acquired = consumer
            .acquire_s3_manifest(
                AcquisitionS3ManifestRequest {
                    demand: demand.clone(),
                    selection,
                    workspace,
                    retry,
                },
                Box::new(Host(control.clone())),
                move |acquired| async move {
                    finalizing.begin_finalization()?;
                    let digests: std::collections::BTreeMap<String, String> = acquired
                        .record()
                        .files
                        .iter()
                        .map(|file| (file.path.clone(), file.sha256.clone()))
                        .collect();
                    Ok((digests, payload))
                },
                // Verified files stay in the stage; publication follows under
                // the model library's own guard, like any finished download.
                |digests, _receipt| async move { Ok(digests) },
            )
            .await;
        let file_sha256 = match acquired {
            Ok(digests) => digests,
            Err(error) => {
                if !retained_transfer(consumer, &demand) {
                    let _ = importer.remove_acquisition_stage(stage).await;
                }
                return Err(S3ModelImportError::Operation(error));
            }
        };
        finalize_stage(
            importer,
            operation.clone(),
            stage,
            StagedDownloadSpec {
                official_name: request.official_name,
                family: request.family,
                source_uri,
                file_sha256,
                hints,
            },
        )
        .await
    }
}

/// Publish a stage to the end, also when the import is dropped meanwhile. These
/// effects belong to the library, not to the consumer's scope, so they hold the
/// operation themselves.
async fn finalize_stage(
    importer: ModelImporter,
    operation: Arc<S3OperationGuard>,
    stage: DownloadRecoveryDestination,
    spec: StagedDownloadSpec,
) -> std::result::Result<ModelImportResult, S3ModelImportError> {
    tokio::spawn(async move {
        let _operation = operation;
        importer.finalize_staged_download(stage, spec).await
    })
    .await
    .map_err(|error| PumasError::Other(format!("S3 import publication failed: {error}")))?
    .map_err(S3ModelImportError::Operation)
}

/// Library stage for one prefix-import operation; stable across retries.
pub(super) fn prefix_stage_name(operation: &str) -> String {
    use sha2::Digest;
    format!(
        "s3-{}",
        &hex::encode(sha2::Sha256::digest(operation.as_bytes()))[..16]
    )
}

fn paths_owned(selection: &crate::acquisition::S3ManifestSelection) -> Vec<String> {
    selection
        .manifest()
        .files()
        .iter()
        .map(|file| file.logical_path().to_owned())
        .collect()
}

/// Whether an unfinished transfer for this demand is retained for a retry.
fn retained_transfer(
    consumer: &crate::acquisition::AcquisitionConsumer,
    demand: &AcquisitionDemand,
) -> bool {
    consumer.retained_transfer(demand).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_dropped_import_holds_its_operation_until_its_last_effect_ends() {
        let root = tempfile::tempdir().unwrap();
        let store = crate::acquisition::AcquisitionStore::new(root.path());
        let service = Arc::new(crate::acquisition::AcquisitionService::new(Arc::new(store)));
        let operations = service.s3_operations();
        let operation = uuid::Uuid::new_v4();
        let usage = S3OperationUse::Import(S3ModelImportControl::new());
        let consumer = Arc::new(service.open_consumer(CONSUMER).unwrap());
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        {
            let _running = RunningImport {
                operation: Arc::new(operations.enter(operation, usage).ok().unwrap()),
                consumer: Some(consumer.clone()),
            };
            let copy = consumer.run_blocking("copy", move || {
                let _ = entered.send(());
                let _ = released.recv();
                Ok(())
            });
            tokio::select! {
                _ = copy => panic!("the copy waits"),
                result = started => result.unwrap(),
            }
        }
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            assert!(operations
                .enter(operation, S3OperationUse::Discard)
                .is_err());
        }
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while operations
                .enter(operation, S3OperationUse::Discard)
                .is_err()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn bundle_progress_separates_acquired_files_current_attempt_and_publication() {
        let control = S3ModelImportControl::new();
        control.0.gate.store(ACTIVE, Ordering::SeqCst);
        control.0.bundle_progress.send_modify(|p| {
            p.files_total = 3;
            p.total_expected_bytes = Some(12);
        });
        let bundle = control.subscribe_bundle();
        let legacy = control.subscribe();
        let mut host = Host(control.clone());
        control.phase(S3ModelImportPhase::Acquiring);
        host.file_started(0);
        host.record_progress(5).await.unwrap();
        assert_eq!(bundle.borrow().downloaded_for_current_file, 5);
        host.file_acquired(0, 5);
        host.file_started(1);
        host.record_progress(2).await.unwrap();
        assert_eq!(bundle.borrow().bytes_acquired, 5);
        assert_eq!(bundle.borrow().files_acquired, 1);
        assert_eq!(bundle.borrow().file_index, Some(1));
        // Retrying/current bytes may go backwards; never counted twice.
        host.record_progress(1).await.unwrap();
        assert_eq!(bundle.borrow().bytes_acquired, 5);
        host.file_acquired(1, 7);
        host.file_started(2);
        host.file_acquired(2, 0);
        assert_eq!(bundle.borrow().bytes_acquired, 12);
        assert_eq!(bundle.borrow().files_acquired, 3);
        assert_eq!(bundle.borrow().file_index, None);
        assert_eq!(legacy.borrow().downloaded_for_current_file, 0);
        assert_eq!(bundle.borrow().phase, S3ModelImportPhase::Acquiring);
        assert!(control.cancel());
        assert_eq!(bundle.borrow().phase, S3ModelImportPhase::Cancelling);
        control.phase(S3ModelImportPhase::Acquiring);
        assert_eq!(bundle.borrow().phase, S3ModelImportPhase::Cancelling);
    }
    #[test]
    fn an_operation_has_one_use_and_a_discard_says_what_holds_it() {
        let operations = super::super::s3_leftovers::S3Operations::default();
        let operation = uuid::Uuid::new_v4();
        let control = S3ModelImportControl::new();
        let refused = || {
            let Err(usage) = operations.enter(operation, S3OperationUse::Discard) else {
                panic!("the operation is in use");
            };
            super::super::s3_leftovers::refusal_while_in_use(&usage).reason
        };
        control.0.gate.store(ACTIVE, Ordering::SeqCst);
        let import = operations
            .enter(operation, S3OperationUse::Import(control.clone()))
            .ok()
            .unwrap();
        assert_eq!(refused(), crate::S3DiscardRefusalReason::Running);
        control.begin_finalization().unwrap();
        assert_eq!(refused(), crate::S3DiscardRefusalReason::Publishing);
        drop(import);
        let discard = operations
            .enter(operation, S3OperationUse::Discard)
            .ok()
            .unwrap();
        assert_eq!(refused(), crate::S3DiscardRefusalReason::Discarding);
        assert!(operations
            .enter(operation, S3OperationUse::Import(control))
            .is_err());
        drop(discard);
        assert!(operations.enter(operation, S3OperationUse::Discard).is_ok());
    }
    #[test]
    fn cancellation_and_finalization_have_one_winner_and_stale_progress_is_ignored() {
        let control = S3ModelImportControl::new();
        let progress = control.subscribe();
        control.0.gate.store(ACTIVE, Ordering::SeqCst);
        assert!(control.cancel());
        assert!(matches!(
            control.begin_finalization(),
            Err(PumasError::DownloadCancelled)
        ));
        control.phase(S3ModelImportPhase::Acquiring);
        assert_eq!(progress.borrow().phase, S3ModelImportPhase::Cancelling);
        control.0.gate.store(FINISHED, Ordering::SeqCst);
        control.phase(S3ModelImportPhase::Cancelled);
        control.phase(S3ModelImportPhase::Cancelling);
        assert_eq!(progress.borrow().phase, S3ModelImportPhase::Cancelled);

        let control = S3ModelImportControl::new();
        let progress = control.subscribe();
        control.0.gate.store(ACTIVE, Ordering::SeqCst);
        control.begin_finalization().unwrap();
        assert!(!control.cancel());
        control.phase(S3ModelImportPhase::Selecting);
        assert_eq!(progress.borrow().phase, S3ModelImportPhase::Finalizing);
    }
}
