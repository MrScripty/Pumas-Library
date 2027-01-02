//! One bounded RPC observation/awaiting worker. Core owns acquisition/publication.
use crate::{contract::*, server::AppState};
use pumas_library::{
    acquisition::{
        AcquisitionConsumer, AcquisitionPhase, AcquisitionRecord, AcquisitionRetryPolicy,
        AcquisitionService, ReservedDirectory, S3Addressing, S3Authentication,
        S3ConditionalManifestEntry, S3ManifestEntry, S3ReaderConfig, S3ReaderOptions,
        S3TransferParallelism, Sha256Evidence,
    },
    models::ModelImportSpec,
    network::RetryConfig,
    PumasError, Result, S3ConditionalBundleModelImportRequest, S3ConditionalModelImportRequest,
    S3ModelImportControl, S3ModelImportError, S3ModelImportPhase, S3ModelImportRequest,
    S3PrefixModelImportRequest,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
pub(crate) struct ImportJob {
    request: S3ImportParams,
    entries: ImportSelection,
    credentials: Option<pumas_library::acquisition::S3Credentials>,
    control: S3ModelImportControl,
    retry: Option<Box<RetainedTransfer>>,
    attempt: Arc<()>,
}
/// Retain exact selection facts through retries; credentials remain separate.
#[derive(Clone)]
enum ImportSelection {
    Versioned(Vec<S3ManifestEntry>),
    ConditionalObject,
    ConditionalManifest(Vec<S3ConditionalManifestEntry>),
    Prefix(Box<PrefixSelection>),
}
/// Non-secret facts of a prefix import. Explicit secrets travel separately in
/// the job's one-use credential slot; ambient modes are re-resolved per attempt.
#[derive(Clone)]
struct PrefixSelection {
    /// `None` means AWS S3 derived from region and bucket.
    endpoint: Option<(String, S3Addressing)>,
    region: String,
    bucket: String,
    prefix: String,
    allow_loopback_http: bool,
    primary: Option<String>,
    /// The requester's model-type and task hints.
    model_type: Option<String>,
    pipeline_tag: Option<String>,
    auth: PrefixAuth,
}
#[derive(Clone)]
enum PrefixAuth {
    Anonymous,
    DefaultChain,
    Profile(String),
    Explicit,
}
/// One request budget for each listing page, HEAD and ranged GET; whole
/// transfers are bounded by the size-derived acquisition budget instead.
const PREFIX_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
#[derive(Clone)]
struct RetainedTransfer {
    request: S3ImportParams,
    entries: ImportSelection,
    /// Desktop reservation; prefix imports stage inside the library instead.
    reservation: Option<ReservedDirectory>,
    record: AcquisitionRecord,
    authenticated: bool,
}
pub(crate) enum Job {
    Import(ImportJob),
    Discovery(discovery::DiscoveryJob),
}
#[path = "s3_imports/discovery.rs"]
mod discovery;
#[path = "s3_imports/leftovers.rs"]
mod leftovers;
struct Current {
    id: String,
    control: S3ModelImportControl,
    progress: watch::Receiver<pumas_library::S3ModelImportProgress>,
    bundle_progress: watch::Receiver<pumas_library::S3ModelBundleProgress>,
    result: Option<S3ImportResultWire>,
    retained: Option<RetainedTransfer>,
    attempt: Arc<()>,
}
struct Inner {
    sender: Option<mpsc::Sender<Job>>,
    /// Why this library takes no imports, when it does not.
    refused: Option<String>,
    current: Option<Current>,
    discovery: Option<discovery::CurrentDiscovery>,
}
#[derive(Clone)]
pub(crate) struct S3Imports(Arc<Mutex<Inner>>);
pub(crate) struct S3ImportWorker {
    client: S3Imports,
    completion: Option<JoinHandle<()>>,
}
fn unavailable() -> PumasError {
    PumasError::Config {
        message: "S3 import observer is unavailable".into(),
    }
}
impl S3Imports {
    pub(crate) fn channel() -> (Self, mpsc::Receiver<Job>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            Self(Arc::new(Mutex::new(Inner {
                sender: Some(sender),
                refused: None,
                current: None,
                discovery: None,
            }))),
            receiver,
        )
    }
    #[cfg(test)]
    pub(crate) fn unavailable() -> Self {
        Self(Arc::new(Mutex::new(Inner {
            sender: None,
            refused: None,
            current: None,
            discovery: None,
        })))
    }
    /// Refuse every import for `reason`.
    pub(crate) fn refuse(&self, reason: String) {
        if let Ok(mut state) = self.0.lock() {
            state.refused = Some(reason);
        }
    }
    pub(crate) fn admit(&self, request: S3ImportParams) -> Result<S3ImportOutcome> {
        if let Err(error) = request.validate().and_then(|()| {
            pumas_library::acquisition::S3Reader::new(source_config(&request))
                .map(|_| ())
                .map_err(|error| PublicError::invalid_params_because(error.to_string()))
        }) {
            return Ok(S3ImportOutcome::Rejected { error });
        }
        self.admit_ready(request, None, None)
    }
    pub(crate) fn admit_authenticated(
        &self,
        request: S3AuthenticatedImportParams,
    ) -> Result<S3ImportOutcome> {
        if let Err(error) = request.validate().and_then(|()| {
            request
                .credentials
                .preflight(source_config(&request.source))
        }) {
            return Ok(S3ImportOutcome::Rejected { error });
        }
        let credentials = request
            .credentials
            .into_native()
            .map_err(|_| unavailable())?;
        self.admit_ready(request.source, Some(credentials), None)
    }
    pub(crate) fn admit_bundle(
        &self,
        request: S3BundleImportParams,
        credentials: Option<S3CredentialParams>,
    ) -> Result<S3ImportOutcome> {
        // Auth configuration must be checked before originals are consumed.
        if let Some(credentials) = &credentials {
            if let Err(error) = request
                .primary()
                .and_then(|primary| credentials.preflight(source_config(&primary)))
            {
                return Ok(S3ImportOutcome::Rejected { error });
            }
        }
        let preflight = || -> std::result::Result<_, PublicError> {
            request.validate()?;
            let primary = request.primary()?;
            // Construction is in-memory; both anonymous and authenticated paths
            // validate the exact native reader and complete set before admission.
            let native_credentials = credentials
                .map(S3CredentialParams::into_native)
                .transpose()?;
            let config = source_config(&primary);
            // Validate with a separate anonymous reader: pure object/namespace
            // checks do not depend on credentials. Auth constructor preflight
            // remains separate to avoid sharing or cloning its capability.
            let reader = pumas_library::acquisition::S3Reader::new(config)
                .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
            let entries = match request.read_mode {
                S3ReadMode::VersionId => {
                    let entries = request.native_entries()?;
                    reader
                        .validate_manifest_entries(&entries)
                        .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
                    ImportSelection::Versioned(entries)
                }
                S3ReadMode::Conditional => {
                    let entries = request.native_conditional_entries()?;
                    reader
                        .validate_conditional_manifest_entries(&entries)
                        .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
                    ImportSelection::ConditionalManifest(entries)
                }
            };
            Ok((primary, entries, native_credentials))
        };
        match preflight() {
            Ok((primary, entries, credentials)) => {
                self.admit_ready(primary, credentials, Some(entries))
            }
            Err(error) => Ok(S3ImportOutcome::Rejected { error }),
        }
    }
    /// Admit an `s3://bucket/prefix` import. The backend detects the model's
    /// layout and primary weight; progress is observed through
    /// `get_s3_model_bundle_import` and cancellation through `cancel_s3_model_import`.
    pub(crate) fn admit_prefix(&self, request: S3PrefixImportParams) -> Result<S3ImportOutcome> {
        let preflight =
            || -> std::result::Result<_, PublicError> {
                request.validate()?;
                let uri = pumas_library::acquisition::S3Uri::parse(&request.uri)
                    .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
                let region = request.region.clone().unwrap_or_else(|| "us-east-1".into());
                let endpoint = request.endpoint.clone().zip(request.addressing).map(
                    |(endpoint, addressing)| {
                        (
                            endpoint,
                            match addressing {
                                S3AddressingWire::Path => S3Addressing::Path,
                                S3AddressingWire::VirtualHosted => S3Addressing::VirtualHosted,
                            },
                        )
                    },
                );
                let selection = PrefixSelection {
                    endpoint,
                    region,
                    bucket: uri.bucket,
                    prefix: uri.prefix,
                    allow_loopback_http: request.allow_loopback_http,
                    primary: request.primary.clone(),
                    model_type: request.model_type.clone(),
                    pipeline_tag: request.pipeline_tag.clone(),
                    auth: PrefixAuth::Anonymous,
                };
                // In-memory construction proves the endpoint/bucket/region shape
                // before any job, reservation or network admission.
                pumas_library::acquisition::S3Reader::new(prefix_source_config(&selection))
                    .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
                Ok(selection)
            };
        let mut selection = match preflight() {
            Ok(selection) => selection,
            Err(error) => return Ok(S3ImportOutcome::Rejected { error }),
        };
        let credentials = match request.credentials {
            S3PrefixCredentialsWire::Anonymous => None,
            S3PrefixCredentialsWire::DefaultChain => {
                selection.auth = PrefixAuth::DefaultChain;
                None
            }
            S3PrefixCredentialsWire::Profile { profile } => {
                selection.auth = PrefixAuth::Profile(profile);
                None
            }
            S3PrefixCredentialsWire::Explicit(credentials) => {
                selection.auth = PrefixAuth::Explicit;
                match credentials.into_native() {
                    Ok(credentials) => Some(credentials),
                    Err(error) => return Ok(S3ImportOutcome::Rejected { error }),
                }
            }
        };
        let (endpoint, addressing) = selection.endpoint.clone().unwrap_or_else(|| {
            let aws =
                S3ReaderConfig::aws(&selection.region, &selection.bucket, PREFIX_REQUEST_TIMEOUT);
            (aws.endpoint, aws.addressing)
        });
        // The shared job template records identity and catalog metadata; the
        // prefix selection owns the actual source and authentication facts.
        let template = S3ImportParams {
            operation_id: request.operation_id,
            endpoint,
            region: selection.region.clone(),
            bucket: selection.bucket.clone(),
            addressing: match addressing {
                S3Addressing::Path => S3AddressingWire::Path,
                S3Addressing::VirtualHosted => S3AddressingWire::VirtualHosted,
            },
            key: selection.prefix.clone(),
            read_mode: S3ReadMode::Conditional,
            version_id: String::new(),
            filename: selection.primary.clone().unwrap_or_default(),
            sha256: String::new(),
            family: request.family,
            official_name: request.official_name,
        };
        self.admit_ready(
            template,
            credentials,
            Some(ImportSelection::Prefix(Box::new(selection))),
        )
    }
    pub(crate) fn bundle_snapshot(&self, id: Option<&str>) -> Result<S3BundleImportObservation> {
        let state = self.0.lock().map_err(|_| unavailable())?;
        let outcome = snapshot_inner(&state, id);
        let bundle_progress = if matches!(outcome, S3ImportOutcome::Running { .. }) {
            state.current.as_ref().map(|current| {
                let p = *current.bundle_progress.borrow();
                S3BundleProgressWire {
                    file_index: p.file_index.and_then(|i| u32::try_from(i).ok()),
                    files_total: p.files_total as u32,
                    files_acquired: p.files_acquired as u32,
                    bytes_acquired: p.bytes_acquired.to_string(),
                    total_expected_bytes: p.total_expected_bytes.map(|b| b.to_string()),
                    total_bytes_observed: (p.bytes_acquired + p.downloaded_for_current_file)
                        .to_string(),
                }
            })
        } else {
            None
        };
        Ok(S3BundleImportObservation {
            outcome,
            bundle_progress,
        })
    }
    fn admit_ready(
        &self,
        request: S3ImportParams,
        credentials: Option<pumas_library::acquisition::S3Credentials>,
        entries: Option<ImportSelection>,
    ) -> Result<S3ImportOutcome> {
        if matches!(
            (&entries, request.read_mode),
            (Some(ImportSelection::Versioned(_)), S3ReadMode::Conditional)
                | (
                    Some(
                        ImportSelection::ConditionalObject
                            | ImportSelection::ConditionalManifest(_)
                    ),
                    S3ReadMode::VersionId
                )
        ) {
            return Ok(S3ImportOutcome::Rejected {
                error: PublicError::invalid_params_because(
                    "the file selection does not match `read_mode`",
                ),
            });
        }
        let mut state = self.0.lock().map_err(|_| unavailable())?;
        if let Some(reason) = &state.refused {
            return Ok(S3ImportOutcome::Rejected {
                error: PublicError {
                    message: std::borrow::Cow::Owned(crate::public_text::public_reason(reason)),
                    ..s3_conflict()
                },
            });
        }
        let Some(sender) = state.sender.as_ref() else {
            return Ok(S3ImportOutcome::Unavailable);
        };
        if sender.is_closed() {
            return Ok(S3ImportOutcome::Unavailable);
        }
        if state.discovery.as_ref().is_some_and(|d| d.result.is_none())
            || state.current.as_ref().is_some_and(|old| {
                old.result.is_none()
                    || old.id == request.operation_id
                    || matches!(
                        old.result,
                        Some(S3ImportResultWire::Failed {
                            retained_work: true,
                            ..
                        }) | Some(S3ImportResultWire::Cancelled {
                            retained_work: true
                        })
                    )
            })
        {
            return Ok(S3ImportOutcome::Rejected {
                error: s3_conflict(),
            });
        }
        let entries = match entries {
            Some(entries) => entries,
            None if request.read_mode == S3ReadMode::Conditional => {
                ImportSelection::ConditionalObject
            }
            None => ImportSelection::Versioned(vec![S3ManifestEntry {
                source_key: request.key.clone(),
                version: request.version_id.clone(),
                logical_path: request.filename.clone(),
                expected_sha256: Sha256Evidence::new("caller.sha256", request.sha256.clone())
                    .map_err(|_| unavailable())?,
            }]),
        };
        let control = S3ModelImportControl::new();
        let attempt = Arc::new(());
        let current = Current {
            id: request.operation_id.clone(),
            control: control.clone(),
            progress: control.subscribe(),
            bundle_progress: control.subscribe_bundle(),
            result: None,
            retained: None,
            attempt: attempt.clone(),
        };
        sender
            .try_send(Job::Import(ImportJob {
                request,
                entries,
                credentials,
                control,
                retry: None,
                attempt,
            }))
            .map_err(|_| unavailable())?;
        state.current = Some(current);
        Ok(snapshot_inner(&state, None))
    }
    pub(crate) fn retry_state(&self, id: Option<&str>) -> Result<S3TransferRetryState> {
        let state = self.0.lock().map_err(|_| unavailable())?;
        let reason = if state.sender.as_ref().is_none_or(mpsc::Sender::is_closed) {
            S3TransferRetryReason::NoLiveCustody
        } else if state.discovery.as_ref().is_some_and(|d| d.result.is_none())
            || state.current.as_ref().is_some_and(|c| c.result.is_none())
        {
            S3TransferRetryReason::Busy
        } else if let Some(current) = state
            .current
            .as_ref()
            .filter(|c| id.is_none_or(|id| id == c.id))
        {
            if let Some(retained) = &current.retained {
                return Ok(S3TransferRetryState::Ready {
                    operation_id: current.id.clone(),
                    authentication_required: retained.authenticated,
                });
            }
            S3TransferRetryReason::NotRetryable
        } else {
            S3TransferRetryReason::NoLiveCustody
        };
        Ok(S3TransferRetryState::Unavailable { reason })
    }
    pub(crate) fn retry(&self, request: S3TransferRetryParams) -> Result<S3ImportOutcome> {
        if let Err(error) = request.validate() {
            return Ok(S3ImportOutcome::Rejected { error });
        }
        let mut state = self.0.lock().map_err(|_| unavailable())?;
        let Some(sender) = state.sender.as_ref().filter(|s| !s.is_closed()) else {
            return Ok(S3ImportOutcome::Unavailable);
        };
        if state.discovery.as_ref().is_some_and(|d| d.result.is_none()) {
            return Ok(S3ImportOutcome::Rejected {
                error: s3_conflict(),
            });
        }
        let Some(current) = state
            .current
            .as_ref()
            .filter(|c| c.id == request.operation_id && c.result.is_some())
        else {
            return Ok(S3ImportOutcome::Rejected {
                error: s3_conflict(),
            });
        };
        let Some(retained) = current.retained.clone() else {
            return Ok(S3ImportOutcome::Rejected {
                error: s3_conflict(),
            });
        };
        // Access material is fresh and consumed by this attempt, never retained.
        if retained.authenticated != request.credentials.is_some() {
            return Ok(S3ImportOutcome::Rejected {
                error: PublicError::invalid_params_because(
                    "`credentials` must be supplied exactly when the original transfer was authenticated",
                ),
            });
        }
        let credentials = match request.credentials {
            Some(credentials) => {
                if let Err(error) =
                    retry_credentials_preflight(&retained.entries, &retained.request, &credentials)
                {
                    return Ok(S3ImportOutcome::Rejected { error });
                }
                Some(credentials.into_native().map_err(|_| unavailable())?)
            }
            None => None,
        };
        let control = S3ModelImportControl::new();
        let attempt = Arc::new(());
        let next = Current {
            id: current.id.clone(),
            progress: control.subscribe(),
            bundle_progress: control.subscribe_bundle(),
            control: control.clone(),
            result: None,
            retained: None,
            attempt: attempt.clone(),
        };
        sender
            .try_send(Job::Import(ImportJob {
                request: retained.request.clone(),
                entries: retained.entries.clone(),
                credentials,
                control,
                retry: Some(Box::new(retained)),
                attempt,
            }))
            .map_err(|_| unavailable())?;
        state.current = Some(next);
        Ok(snapshot_inner(&state, None))
    }
    pub(crate) fn snapshot(&self, id: Option<&str>) -> Result<S3ImportOutcome> {
        let state = self.0.lock().map_err(|_| unavailable())?;
        Ok(snapshot_inner(&state, id))
    }
    pub(crate) fn cancel(&self, id: &str) -> Result<S3ImportCancelOutcome> {
        let state = self.0.lock().map_err(|_| unavailable())?;
        let accepted = state
            .current
            .as_ref()
            .is_some_and(|job| job.id == id && job.result.is_none() && job.control.cancel());
        Ok(S3ImportCancelOutcome {
            accepted,
            outcome: snapshot_inner(&state, Some(id)),
        })
    }
    pub(crate) fn close(&self) {
        // Poisoned observations still refuse service; shutdown must nevertheless
        // revoke admission and wake cancellation so the owned worker can drain.
        let mut state = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        state.sender.take();
        if let Some(discovery) = &state.discovery {
            discovery.cancel.send_replace(true);
        }
        if let Some(current) = &state.current {
            current.control.cancel();
        }
    }
    fn finish(
        &self,
        id: &str,
        attempt: &Arc<()>,
        result: S3ImportResultWire,
        retained: Option<RetainedTransfer>,
    ) {
        if let Ok(mut state) = self.0.lock() {
            if let Some(current) = state
                .current
                .as_mut()
                .filter(|current| current.id == id && Arc::ptr_eq(&current.attempt, attempt))
            {
                current.result = Some(result);
                current.retained = retained;
            }
        }
    }
}
/// A fixed reason per S3 source failure kind. Text the S3 service sent back
/// (protocol errors) and client internals are never forwarded. Refusals carry
/// the store's documented reason and corrective action.
fn source_failure_reason(
    error: &pumas_library::acquisition::S3ReaderError,
) -> std::borrow::Cow<'static, str> {
    use pumas_library::acquisition::S3ReaderError;
    match error {
        S3ReaderError::Refused(reason) => {
            format!("The object store refused the request: {reason}.").into()
        }
        // Configuration reasons are fixed, Pumas-authored phrases.
        S3ReaderError::Configuration(reason) => {
            format!("The S3 source configuration was refused: {reason}.").into()
        }
        other => source_failure_text(other).into(),
    }
}
fn source_failure_text(error: &pumas_library::acquisition::S3ReaderError) -> &'static str {
    use pumas_library::acquisition::S3ReaderError;
    match error {
        S3ReaderError::Refused(_) => "The object store refused the request.",
        S3ReaderError::Configuration(_) => "The S3 source configuration was refused.",
        S3ReaderError::Manifest(_) => "The S3 file selection was refused.",
        S3ReaderError::Client(_) => "The S3 client could not be constructed.",
        S3ReaderError::Changed => {
            "The selected S3 object version, validator, size or range changed during the transfer."
        }
        S3ReaderError::Unavailable => "The S3 object or selected version is unavailable.",
        S3ReaderError::Protocol(_) => "An S3 request failed.",
        S3ReaderError::InvalidRange => "An S3 range was empty or outside the selected object.",
        S3ReaderError::BodyLength => "An S3 body did not match the requested byte count.",
        S3ReaderError::TimedOut => "An S3 operation exceeded its time budget.",
        S3ReaderError::Write(_) => "The transferred bytes could not be written locally.",
    }
}

fn snapshot_inner(state: &Inner, id: Option<&str>) -> S3ImportOutcome {
    if state.sender.as_ref().is_none_or(mpsc::Sender::is_closed) {
        return S3ImportOutcome::Unavailable;
    }
    let Some(current) = &state.current else {
        return match id {
            Some(id) => S3ImportOutcome::NotFound {
                operation_id: id.into(),
            },
            None => S3ImportOutcome::Idle,
        };
    };
    if id.is_some_and(|id| id != current.id) {
        return S3ImportOutcome::NotFound {
            operation_id: id.unwrap().into(),
        };
    }
    if let Some(result) = &current.result {
        S3ImportOutcome::Finished {
            operation_id: current.id.clone(),
            result: result.clone(),
        }
    } else {
        let progress = *current.progress.borrow();
        S3ImportOutcome::Running {
            operation_id: current.id.clone(),
            progress: S3ImportProgressWire {
                phase: phase(progress.phase),
                downloaded_for_current_file: progress.downloaded_for_current_file.to_string(),
            },
        }
    }
}
fn phase(phase: S3ModelImportPhase) -> S3ImportPhaseWire {
    match phase {
        S3ModelImportPhase::Pending => S3ImportPhaseWire::Pending,
        S3ModelImportPhase::Selecting => S3ImportPhaseWire::Selecting,
        S3ModelImportPhase::Acquiring => S3ImportPhaseWire::Acquiring,
        S3ModelImportPhase::Cancelling => S3ImportPhaseWire::Cancelling,
        S3ModelImportPhase::Finalizing => S3ImportPhaseWire::Finalizing,
        S3ModelImportPhase::Completed => S3ImportPhaseWire::Completed,
        S3ModelImportPhase::Cancelled => S3ImportPhaseWire::Cancelled,
        S3ModelImportPhase::Failed => S3ImportPhaseWire::Failed,
        S3ModelImportPhase::Interrupted => S3ImportPhaseWire::Interrupted,
    }
}
impl S3ImportWorker {
    pub(crate) fn start(state: Arc<AppState>, mut receiver: mpsc::Receiver<Job>) -> Self {
        let client = state.s3_imports.clone();
        let observer = client.clone();
        let completion = tokio::spawn(async move {
            while let Some(job) = receiver.recv().await {
                match job {
                    Job::Import(job) => {
                        let id = job.request.operation_id.clone();
                        let attempt = job.attempt.clone();
                        let (result, retained) = run(&state, job).await;
                        observer.finish(&id, &attempt, result, retained);
                    }
                    Job::Discovery(job) => {
                        let id = job.id.clone();
                        let result = discovery::run(job).await;
                        observer.finish_discovery(&id, result);
                    }
                }
            }
        });
        Self {
            client,
            completion: Some(completion),
        }
    }
    pub(crate) async fn shutdown(mut self) -> anyhow::Result<()> {
        self.client.close();
        self.completion
            .take()
            .expect("owned worker")
            .await
            .map_err(|_| anyhow::anyhow!("S3 RPC import worker failed"))
    }
}
impl Drop for S3ImportWorker {
    fn drop(&mut self) {
        self.client.close();
    }
}
fn failure(
    error: PublicError,
    retained_work: bool,
    published_model_id: Option<String>,
) -> S3ImportResultWire {
    S3ImportResultWire::Failed {
        error,
        retained_work,
        published_model_id,
    }
}
async fn prepare_workspace<T: Send + 'static>(
    acquisition: &Arc<AcquisitionService>,
    retry: Option<RetainedTransfer>,
    prepare: impl FnOnce() -> Result<T> + Send + 'static,
) -> std::result::Result<
    (AcquisitionConsumer, T),
    Box<(S3ImportResultWire, Option<RetainedTransfer>)>,
> {
    let consumer = match acquisition.open_consumer("rpc.s3.workspace") {
        Ok(consumer) => consumer,
        Err(error) => {
            return Err(Box::new((
                failure(PublicError::from_pumas(&error), retry.is_some(), None),
                retry,
            )));
        }
    };
    // Keep effect results nested: only an outer capacity refusal proves that
    // the reservation/validation closure never ran. A same-typed error from
    // inside that closure must not restore custody after possible effects.
    let prepared = consumer
        .run_blocking("reserve or validate desktop S3 workspace", move || {
            Ok(prepare())
        })
        .await;
    let (error, unstarted) = match prepared {
        Ok(Ok(reservation)) => return Ok((consumer, reservation)),
        Ok(Err(error)) => (error, false),
        Err(error) => {
            let unstarted = matches!(error, PumasError::AcquisitionCapacityExhausted { .. });
            (error, unstarted)
        }
    };
    if consumer.shutdown().await.is_err() {
        return Err(Box::new((
            failure(PublicError::internal(), true, None),
            None,
        )));
    }
    if unstarted {
        Err(Box::new((
            failure(PublicError::from_pumas(&error), retry.is_some(), None),
            retry,
        )))
    } else {
        Err(Box::new((
            failure(PublicError::from_pumas(&error), true, None),
            None,
        )))
    }
}
async fn run(state: &AppState, job: ImportJob) -> (S3ImportResultWire, Option<RetainedTransfer>) {
    let ImportJob {
        request,
        entries,
        credentials,
        control,
        retry,
        attempt: _,
    } = job;
    let retry = retry.map(|retained| *retained);
    if let ImportSelection::Prefix(selection) = &entries {
        let selection = (**selection).clone();
        return run_prefix(state, request, selection, credentials, control, retry).await;
    }
    if matches!(
        control.subscribe().borrow().phase,
        S3ModelImportPhase::Cancelled
    ) {
        // An explicitly retried operation still owns its prior inputs.
        return (
            S3ImportResultWire::Cancelled {
                retained_work: retry.is_some(),
            },
            retry,
        );
    }
    let authenticated = credentials.is_some();
    let template = request.clone();
    let original_entries = entries.clone();
    let root = state.api.launcher_data_dir();
    let id = request.operation_id.clone();
    let store = state.api.acquisition().store().clone();
    let receipts = state.api.acquisition().clone();
    let models_root = state.api.model_library().library_root().to_owned();
    let previous = retry.as_ref().map(|r| r.record.clone());
    let prepared = prepare_workspace(state.api.acquisition(), retry.clone(), move || {
        let records = || {
            let canonical_root = std::fs::canonicalize(&root)?;
            if canonical_root.starts_with(std::fs::canonicalize(&models_root)?) {
                return Err(PumasError::Validation {
                    field: "s3.workspace_layout".into(),
                    message: "S3 staging must remain outside model discovery".into(),
                });
            }
            store.acquisitions()
        };
        if let Some(retained) = retry {
            let records = records()?;
            let reservation = retained.reservation.ok_or_else(unavailable)?;
            reservation.validate()?;
            let current = records.get(&retained.record.id).ok_or_else(unavailable)?;
            if current != &retained.record
                || !matches!(
                    current.phase,
                    AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady
                )
                || receipts.consumer_receipt(current.id)?.is_some()
                || records.values().any(|r| {
                    r.demand.consumer == "model.s3.workflow"
                        && matches!(r.phase, AcquisitionPhase::Using { .. })
                })
            {
                return Err(PumasError::Validation {
                    field: "s3.retained_work".into(),
                    message: "Retained transfer changed or requires publication reconciliation"
                        .into(),
                });
            }
            return Ok(Ok(reservation));
        }
        // A first attempt that is refused before its folder exists kept nothing.
        let records = match records() {
            Ok(records) => records,
            Err(refused) => return Ok(Err(refused)),
        };
        let mut earlier = records
            .values()
            .filter(|r| r.demand.consumer == "model.s3.workflow");
        if earlier.clone().any(|r| r.demand.operation == id) {
            return Err(PumasError::Validation {
                field: "s3.retained_work".into(),
                message: "Existing S3 demand requires its exact result or reconciliation".into(),
            });
        }
        if earlier.any(|r| matches!(r.phase, AcquisitionPhase::Using { .. })) {
            return Ok(Err(PumasError::Validation {
                field: "s3.retained_work".into(),
                message: "An earlier S3 import still holds files that were not added to the library. Discard its files, then import again.".into(),
            }));
        }
        let folder = root.join(format!(".s3-import-{id}"));
        match reserve(root, &id) {
            Err(refused) if std::fs::symlink_metadata(folder).is_err() => Ok(Err(refused)),
            reserved => reserved.map(Ok),
        }
    })
    .await;
    let (consumer, reservation) = match prepared {
        Ok((consumer, Ok(reservation))) => (consumer, reservation),
        // Nothing was reserved, so this import keeps no other from starting.
        Ok((consumer, Err(refused))) => {
            let error = if consumer.shutdown().await.is_ok() {
                PublicError::from_pumas(&refused)
            } else {
                PublicError::internal()
            };
            return (failure(error, false, None), None);
        }
        Err(result) => return *result,
    };
    let mut drained_operation = false;
    let result = match reservation
        .acquisition_workspace()
        .and_then(|workspace| make_request(request, workspace, credentials, entries))
    {
        Err(error) => failure(PublicError::from_pumas(&error), true, None),
        Ok(request) => match request.run(&state.api, control).await {
            Ok(result) => {
                let model_id = result.model_id;
                let cleanup = consumer
                    .run_blocking("clean settled desktop S3 input", move || {
                        reservation.clear_contents()?;
                        reservation.remove_empty()
                    })
                    .await;
                let result = match (result.success, model_id, cleanup) {
                    (true, Some(model_id), Ok(())) => S3ImportResultWire::Completed { model_id },
                    (_, model_id, _) => failure(PublicError::internal(), true, model_id),
                };
                let result = if consumer.shutdown().await.is_ok() {
                    result
                } else {
                    failure(
                        PublicError::internal(),
                        true,
                        match result {
                            S3ImportResultWire::Completed { model_id } => Some(model_id),
                            S3ImportResultWire::Failed {
                                published_model_id, ..
                            } => published_model_id,
                            _ => None,
                        },
                    )
                };
                return (result, None);
            }
            Err(S3ModelImportError::Operation(PumasError::DownloadCancelled)) => {
                drained_operation = true;
                S3ImportResultWire::Cancelled {
                    retained_work: true,
                }
            }
            Err(S3ModelImportError::Operation(error)) => {
                drained_operation = true;
                failure(PublicError::from_pumas(&error), true, None)
            }
            Err(S3ModelImportError::Source(error)) => {
                drained_operation = true;
                failure(
                    PublicError::unavailable_because(source_failure_reason(&error)),
                    true,
                    None,
                )
            }
            Err(S3ModelImportError::Drain {
                published_result, ..
            }) => failure(
                PublicError::internal(),
                true,
                published_result.and_then(|r| r.model_id),
            ),
        },
    };
    let held = reservation.clone();
    let store = state.api.acquisition().store().clone();
    let receipts = state.api.acquisition().clone();
    let operation = template.operation_id.clone();
    let first_attempt = previous.is_none();
    let retained_record = if drained_operation {
        consumer
            .run_blocking("observe exact retained S3 transfer", move || {
                Ok((|| {
                    held.validate()?;
                    let record = store
                        .acquisitions()?
                        .into_values()
                        .find(|r| {
                            r.demand.consumer == "model.s3.workflow"
                                && r.demand.operation == operation
                        })
                        .ok_or_else(unavailable)?;
                    if record.workspace != *held.workspace_identity()
                        || !matches!(
                            record.phase,
                            AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady
                        )
                        || receipts.consumer_receipt(record.id)?.is_some()
                        || previous.as_ref().is_some_and(|p| {
                            p.id != record.id
                                || p.demand != record.demand
                                || p.manifest != record.manifest
                                || p.workspace != record.workspace
                        })
                    {
                        return Err(unavailable());
                    }
                    Ok(record)
                })())
            })
            .await
            .ok()
            .and_then(std::result::Result::ok)
    } else {
        None
    };
    // A first attempt that failed before any acquisition was admitted (for
    // example a refused listing or a wrong region) holds only its empty
    // reservation. Release it so the refusal does not occupy the import slot.
    let (result, reservation) = match retained_record {
        None if drained_operation && first_attempt => {
            let store = state.api.acquisition().store().clone();
            let operation = template.operation_id.clone();
            let unused = reservation;
            let released = consumer
                .run_blocking("release unused S3 reservation", move || {
                    Ok((|| -> Result<Option<ReservedDirectory>> {
                        if store.acquisitions()?.values().any(|r| {
                            r.demand.consumer == "model.s3.workflow"
                                && r.demand.operation == operation
                        }) {
                            return Ok(Some(unused));
                        }
                        unused.clear_contents()?;
                        unused.remove_empty()?;
                        Ok(None)
                    })())
                })
                .await;
            match released {
                Ok(Ok(None)) => (without_retained_work(result), None),
                Ok(Ok(Some(unused))) => (result, Some(unused)),
                _ => (result, None),
            }
        }
        _ => (result, Some(reservation)),
    };
    if consumer.shutdown().await.is_err() {
        return (failure(PublicError::internal(), true, None), None);
    }
    // Both scopes have drained before the original physical reservation becomes retryable.
    (
        result,
        retained_record
            .zip(reservation)
            .map(|(record, reservation)| RetainedTransfer {
                request: template,
                entries: original_entries,
                reservation: Some(reservation),
                record,
                authenticated,
            }),
    )
}

fn without_retained_work(result: S3ImportResultWire) -> S3ImportResultWire {
    match result {
        S3ImportResultWire::Failed {
            error,
            published_model_id,
            ..
        } => S3ImportResultWire::Failed {
            error,
            retained_work: false,
            published_model_id,
        },
        S3ImportResultWire::Cancelled { .. } => S3ImportResultWire::Cancelled {
            retained_work: false,
        },
        other => other,
    }
}

enum NativeImportRequest {
    Versioned(S3ModelImportRequest),
    Conditional(S3ConditionalModelImportRequest),
    ConditionalManifest(S3ConditionalBundleModelImportRequest),
}
impl NativeImportRequest {
    #[allow(
        clippy::result_large_err,
        reason = "forwards the library's public error type unchanged"
    )]
    async fn run(
        self,
        api: &pumas_library::PumasApi,
        control: S3ModelImportControl,
    ) -> std::result::Result<pumas_library::model_library::ModelImportResult, S3ModelImportError>
    {
        match self {
            Self::Versioned(request) => api.import_s3_model(request, control).await,
            Self::Conditional(request) => api.import_s3_conditional_model(request, control).await,
            Self::ConditionalManifest(request) => {
                api.import_s3_conditional_bundle(request, control).await
            }
        }
    }
}

fn make_request(
    request: S3ImportParams,
    workspace: pumas_library::acquisition::AcquisitionWorkspace,
    credentials: Option<pumas_library::acquisition::S3Credentials>,
    entries: ImportSelection,
) -> Result<NativeImportRequest> {
    let operation_id = request
        .operation_id
        .parse()
        .map_err(|_| PumasError::Validation {
            field: "s3.operation_id".into(),
            message: "Invalid S3 operation identity".into(),
        })?;
    let key = request.key.clone();
    let sha256 = request.sha256.clone();
    let mut native = S3ModelImportRequest {
        operation_id,
        source: source_config(&request),
        credentials,
        entries: Vec::new(),
        import: ModelImportSpec {
            path: request.filename,
            family: request.family,
            official_name: request.official_name,
            model_type: None,
            repo_id: None,
            subtype: None,
            tags: None,
            security_acknowledged: None,
        },
        workspace,
        retry: AcquisitionRetryPolicy {
            attempts: Some(3),
            elapsed: Duration::from_secs(600),
            backoff: RetryConfig::default(),
        },
    };
    match entries {
        ImportSelection::Versioned(entries) => {
            native.entries = entries;
            Ok(NativeImportRequest::Versioned(native))
        }
        ImportSelection::ConditionalObject => Ok(NativeImportRequest::Conditional(
            S3ConditionalModelImportRequest {
                operation_id: native.operation_id,
                source: native.source,
                credentials: native.credentials,
                source_key: key,
                expected_sha256: Sha256Evidence::new("caller.sha256", sha256).map_err(|_| {
                    PumasError::Validation {
                        field: "s3.sha256".into(),
                        message: "A whole-file SHA-256 declaration is required".into(),
                    }
                })?,
                import: native.import,
                workspace: native.workspace,
                retry: native.retry,
            },
        )),
        ImportSelection::Prefix(_) => Err(unavailable()),
        ImportSelection::ConditionalManifest(entries) => Ok(
            NativeImportRequest::ConditionalManifest(S3ConditionalBundleModelImportRequest {
                operation_id: native.operation_id,
                source: native.source,
                credentials: native.credentials,
                entries,
                import: native.import,
                workspace: native.workspace,
                retry: native.retry,
            }),
        ),
    }
}

fn reserve(root: PathBuf, id: &str) -> Result<ReservedDirectory> {
    use cap_std::fs::Dir;
    // All creation is relative to held parent authority, with no recursive
    // locator-based cleanup. Retained inputs survive failures/process exit.
    if !std::fs::symlink_metadata(&root)?.is_dir() {
        return Err(unavailable());
    }
    let parent = Arc::new(Dir::open_ambient_dir(&root, cap_std::ambient_authority())?);
    let parent_identity = same_file::Handle::from_file(parent.try_clone()?.into_std_file())?;
    let relative = PathBuf::from(format!(".s3-import-{id}"));
    parent.create_dir(&relative)?;
    let child = Arc::new(parent.open_dir(&relative)?);
    let child_identity = same_file::Handle::from_file(child.try_clone()?.into_std_file())?;
    let child_path = root.join(&relative);
    let validate_root = root.clone();
    ReservedDirectory::capture(
        &root,
        Path::new(&relative),
        Arc::new((parent, child)),
        move || {
            if std::fs::symlink_metadata(&validate_root)?
                .file_type()
                .is_symlink()
                || std::fs::symlink_metadata(&child_path)?
                    .file_type()
                    .is_symlink()
                || same_file::Handle::from_path(&validate_root)? != parent_identity
                || same_file::Handle::from_path(&child_path)? != child_identity
            {
                return Err(PumasError::Validation {
                    field: "s3.workspace".into(),
                    message: "S3 input reservation changed".into(),
                });
            }
            Ok(())
        },
    )
}

/// A prefix import stages in the library (named for its operation) and is
/// finalized like any download, so it needs no desktop reservation. A failed
/// transfer whose record is unfinished stays retryable under the same ID.
async fn run_prefix(
    state: &AppState,
    request: S3ImportParams,
    selection: PrefixSelection,
    credentials: Option<pumas_library::acquisition::S3Credentials>,
    control: S3ModelImportControl,
    retry: Option<RetainedTransfer>,
) -> (S3ImportResultWire, Option<RetainedTransfer>) {
    if matches!(
        control.subscribe().borrow().phase,
        S3ModelImportPhase::Cancelled
    ) {
        return (
            S3ImportResultWire::Cancelled {
                retained_work: retry.is_some(),
            },
            retry,
        );
    }
    let authenticated = credentials.is_some();
    let operation_id = match request.operation_id.parse() {
        Ok(id) => id,
        Err(_) => {
            return (
                failure(
                    PublicError::invalid_params_because("invalid operation ID"),
                    false,
                    None,
                ),
                None,
            )
        }
    };
    let authentication = match (&selection.auth, credentials) {
        (PrefixAuth::Anonymous, None) => S3Authentication::Anonymous,
        (PrefixAuth::DefaultChain, None) => S3Authentication::DefaultChain,
        (PrefixAuth::Profile(name), None) => S3Authentication::Profile(name.clone()),
        (PrefixAuth::Explicit, Some(credentials)) => S3Authentication::Explicit(credentials),
        _ => {
            return (
                failure(
                    PublicError::invalid_params_because(
                        "explicit credentials are required exactly for the explicit mode",
                    ),
                    false,
                    None,
                ),
                None,
            )
        }
    };
    let native = S3PrefixModelImportRequest {
        operation_id,
        source: prefix_source_config(&selection),
        options: S3ReaderOptions {
            authentication,
            parallelism: S3TransferParallelism::default(),
        },
        prefix: selection.prefix.clone(),
        primary: selection.primary.clone(),
        family: request.family.clone(),
        official_name: request.official_name.clone(),
        tags: None,
        model_type: selection.model_type.clone(),
        pipeline_tag: selection.pipeline_tag.clone(),
        retry: None,
        follow_aws_region: selection.endpoint.is_none(),
    };
    let result = state.api.import_s3_prefix_model(native, control).await;
    let result = match result {
        Ok(result) => {
            return match (result.success, result.model_id) {
                (true, Some(model_id)) => (S3ImportResultWire::Completed { model_id }, None),
                (_, model_id) => (
                    failure(
                        PublicError::unavailable_because(
                            result
                                .error
                                .unwrap_or_else(|| "The model could not be finalized.".into()),
                        ),
                        false,
                        model_id,
                    ),
                    None,
                ),
            }
        }
        Err(S3ModelImportError::Operation(PumasError::DownloadCancelled)) => {
            S3ImportResultWire::Cancelled {
                retained_work: false,
            }
        }
        Err(S3ModelImportError::Operation(error)) => {
            failure(PublicError::from_pumas(&error), false, None)
        }
        Err(S3ModelImportError::Source(error)) => failure(
            PublicError::unavailable_because(source_failure_reason(&error)),
            false,
            None,
        ),
        Err(S3ModelImportError::Drain {
            published_result, ..
        }) => failure(
            PublicError::internal(),
            false,
            published_result.and_then(|r| r.model_id),
        ),
    };
    // An unfinished transfer keeps its staged bytes and record for a retry, and
    // so does a finished one whose finalization failed (its files are adopted
    // and still staged; a retry resumes at finalization). Once the stage has
    // moved into the library, there is nothing left to retry or to discard.
    let operation = request.operation_id.clone();
    let staged = state.api.s3_prefix_stage_remains(operation_id).await;
    let retained = state
        .api
        .acquisition()
        .store()
        .acquisitions()
        .ok()
        .and_then(|records| {
            records.into_values().find(|record| {
                record.demand.consumer == "model.s3.workflow"
                    && record.demand.operation == operation
                    && match record.phase {
                        AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady => true,
                        AcquisitionPhase::Adopted { .. } => staged,
                        _ => false,
                    }
            })
        })
        .map(|record| RetainedTransfer {
            request,
            entries: ImportSelection::Prefix(Box::new(selection)),
            reservation: None,
            record,
            authenticated,
        });
    let result = match (result, retained.is_some()) {
        (
            S3ImportResultWire::Failed {
                error,
                published_model_id,
                ..
            },
            true,
        ) => S3ImportResultWire::Failed {
            error,
            retained_work: true,
            published_model_id,
        },
        (S3ImportResultWire::Cancelled { .. }, true) => S3ImportResultWire::Cancelled {
            retained_work: true,
        },
        (result, _) => result,
    };
    (result, retained)
}

fn prefix_source_config(selection: &PrefixSelection) -> S3ReaderConfig {
    match &selection.endpoint {
        Some((endpoint, addressing)) => S3ReaderConfig {
            endpoint: endpoint.clone(),
            region: selection.region.clone(),
            bucket: selection.bucket.clone(),
            addressing: *addressing,
            allow_http: selection.allow_loopback_http,
            operation_timeout: PREFIX_REQUEST_TIMEOUT,
        },
        None => S3ReaderConfig::aws(&selection.region, &selection.bucket, PREFIX_REQUEST_TIMEOUT),
    }
}

/// Fresh retry credentials for a retained transfer. Prefix sources may be
/// loopback HTTP (local MinIO); the HTTPS-only constructor preflight would
/// refuse them, so they get shape validation here and their reader is built by
/// `S3Reader::connect`, which applies the loopback rule, when the retry runs.
fn retry_credentials_preflight(
    entries: &ImportSelection,
    request: &S3ImportParams,
    credentials: &S3CredentialParams,
) -> std::result::Result<(), PublicError> {
    match entries {
        ImportSelection::Prefix(_) => credentials.validate_only(),
        _ => credentials.preflight(source_config(request)),
    }
}

fn source_config(request: &S3ImportParams) -> S3ReaderConfig {
    S3ReaderConfig {
        endpoint: request.endpoint.clone(),
        region: request.region.clone(),
        bucket: request.bucket.clone(),
        addressing: match request.addressing {
            S3AddressingWire::Path => S3Addressing::Path,
            S3AddressingWire::VirtualHosted => S3Addressing::VirtualHosted,
        },
        allow_http: false,
        operation_timeout: Duration::from_secs(30),
    }
}

#[cfg(test)]
#[path = "s3_imports/tests.rs"]
mod tests;

#[cfg(all(test, target_os = "linux", not(feature = "inference-plugins")))]
#[path = "s3_imports/discovery_tests.rs"]
mod discovery_tests;

#[cfg(all(test, target_os = "linux", not(feature = "inference-plugins")))]
#[path = "s3_imports/retry_tests.rs"]
mod retry_tests;
