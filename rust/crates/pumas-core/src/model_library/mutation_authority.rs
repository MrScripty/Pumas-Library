//! Shared authority for destructive model-library mutations.

use crate::acquisition::store::{AcquisitionProof, AcquisitionTransferProof, AcquisitionUseProof};
use crate::api::RuntimeTasks;
use crate::index::{IntentDeletionClaimResult, ModelIndex};
use crate::model_library::download_recovery::{
    DownloadDestinationRoot, DownloadRecoveryDestination, RootExecutionGrant,
};
use crate::model_library::download_store::{
    DownloadAdmissionDomain, DownloadPersistence, HfCompletionReceipt, HfCompletionReceiptRequest,
    PersistedDestinationIdentity, PersistedDownloadInventory,
};
use crate::{PumasError, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use uuid::Uuid;

/// One operation-scoped decision between cancellation and durable completion.
/// It replaces the download's boolean cancellation flag so the receipt boundary
/// has a single atomic winner.
pub(crate) struct DownloadCancellation {
    state: AtomicU8,
    decision_changed: tokio::sync::Notify,
}

impl DownloadCancellation {
    const ACTIVE: u8 = 0;
    const CANCEL_PREPARING: u8 = 1;
    const CANCELLED: u8 = 2;
    const COMPLETING: u8 = 3;

    pub(crate) fn new() -> Self {
        Self {
            state: AtomicU8::new(Self::ACTIVE),
            decision_changed: tokio::sync::Notify::new(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::CANCELLED
    }

    /// Reserve the cancellation decision before replacing the worker owner.
    /// The returned boolean says whether this caller must commit or roll back
    /// the reservation after installing the finalizer.
    pub(crate) fn prepare_cancel(&self) -> Option<bool> {
        loop {
            match self.state.load(Ordering::Acquire) {
                Self::ACTIVE => {
                    if self
                        .state
                        .compare_exchange(
                            Self::ACTIVE,
                            Self::CANCEL_PREPARING,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        return Some(true);
                    }
                }
                Self::CANCELLED => return Some(false),
                Self::CANCEL_PREPARING | Self::COMPLETING => return None,
                _ => return None,
            }
        }
    }

    pub(crate) fn finish_cancel(&self, prepared: bool) -> bool {
        if !prepared {
            return self.state.load(Ordering::Acquire) == Self::CANCELLED;
        }
        let committed = self
            .state
            .compare_exchange(
                Self::CANCEL_PREPARING,
                Self::CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        self.decision_changed.notify_waiters();
        committed
    }

    pub(crate) fn abort_cancel(&self, prepared: bool) {
        if prepared {
            let _ = self.state.compare_exchange(
                Self::CANCEL_PREPARING,
                Self::ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.decision_changed.notify_waiters();
        }
    }

    pub(crate) async fn claim_completion(&self) -> bool {
        loop {
            // Register before observing the reservation so a concurrent commit
            // or rollback cannot be lost between the observation and wait.
            let changed = self.decision_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            match self.state.compare_exchange(
                Self::ACTIVE,
                Self::COMPLETING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) | Err(Self::COMPLETING) => return true,
                Err(Self::CANCEL_PREPARING) => changed.await,
                Err(_) => return false,
            }
        }
    }
}

/// Model policy composes exact neutral proof with the current HF admission
/// and its already-held native grant. Stage types expose no generic bypass.
pub(crate) struct ModelFinalImportCapability(ModelImportProof);
pub(crate) struct ModelPartialImportCapability(ModelImportProof);

/// Primary-library deletion shares native exclusion with its HF owner, while
/// retaining exact-destination effects and admission exclusion until settlement.
pub(crate) struct ModelDeletionExecution {
    grant: Arc<RootExecutionGrant>,
    destination: PersistedDestinationIdentity,
    _effects: tokio::sync::OwnedMutexGuard<()>,
    _admission: tokio::sync::OwnedRwLockWriteGuard<()>,
}

impl ModelDeletionExecution {
    pub(crate) fn new(
        grant: Arc<RootExecutionGrant>,
        destination: PersistedDestinationIdentity,
        effects: tokio::sync::OwnedMutexGuard<()>,
        admission: tokio::sync::OwnedRwLockWriteGuard<()>,
    ) -> Self {
        Self {
            grant,
            destination,
            _effects: effects,
            _admission: admission,
        }
    }

    pub(crate) fn grant_for(
        &self,
        destination: &DownloadRecoveryDestination,
    ) -> Result<Arc<RootExecutionGrant>> {
        self.grant.validate_root(&destination.execution_root())?;
        if self.destination != destination.persisted_identity()? {
            return Err(import_invalid(
                "Deletion execution does not identify its admitted destination",
            ));
        }
        Ok(self.grant.clone())
    }
}

struct ModelImportProof {
    acquisition: AcquisitionProof,
    grant: Arc<RootExecutionGrant>,
    download_id: String,
    domain: DownloadAdmissionDomain,
    downloads: Option<Arc<DownloadPersistence>>,
    completion_decision: Option<Arc<DownloadCancellation>>,
}

impl ModelFinalImportCapability {
    pub(crate) fn new(
        proof: AcquisitionUseProof,
        download_id: &str,
        domain: DownloadAdmissionDomain,
        grant: Arc<RootExecutionGrant>,
        completion_decision: Arc<DownloadCancellation>,
    ) -> Self {
        Self(ModelImportProof {
            acquisition: proof.into_proof(),
            grant,
            download_id: download_id.into(),
            domain,
            downloads: None,
            completion_decision: Some(completion_decision),
        })
    }

    pub(crate) fn validate_provenance(
        &self,
        download_id: &str,
        repo_id: &str,
        revision: &str,
        files: &[String],
    ) -> Result<()> {
        self.0
            .validate_provenance(download_id, repo_id, revision, files)
    }
}

impl ModelPartialImportCapability {
    pub(crate) fn new(
        proof: AcquisitionTransferProof,
        download_id: &str,
        domain: DownloadAdmissionDomain,
        grant: Arc<RootExecutionGrant>,
    ) -> Self {
        Self(ModelImportProof {
            acquisition: proof.into_proof(),
            grant,
            download_id: download_id.into(),
            domain,
            downloads: None,
            completion_decision: None,
        })
    }

    pub(crate) fn validate_provenance(
        &self,
        download_id: &str,
        repo_id: &str,
        revision: &str,
        files: &[String],
    ) -> Result<()> {
        self.0
            .validate_provenance(download_id, repo_id, revision, files)
    }
}

impl ModelImportProof {
    fn validate(
        &self,
        downloads: &DownloadPersistence,
        destination: &PersistedDestinationIdentity,
        partial: bool,
    ) -> Result<()> {
        let record = self.acquisition.record();
        if record.demand.consumer != "hf.model"
            || record.workspace.root_identity != destination.library_root
            || record.workspace.relative_target != destination.relative_target
            || if partial {
                record.phase != crate::acquisition::AcquisitionPhase::Transferring
            } else {
                !matches!(
                    record.phase,
                    crate::acquisition::AcquisitionPhase::Using { .. }
                )
            }
        {
            return Err(import_invalid(
                "Model import proof does not identify its stage/workspace",
            ));
        }
        let files = record
            .manifest
            .files()
            .iter()
            .map(|file| file.logical_path().to_string())
            .collect::<Vec<_>>();
        let (inventory, current) = downloads.load_import_custody_strict(Some((
            &self.download_id,
            &record.demand.operation,
            self.domain,
            destination,
            &files,
        )))?;
        self.acquisition
            .validate_current(&downloads.acquisition_store(), &current)?;
        let admission = inventory
            .queue_admissions
            .get(&self.download_id)
            .ok_or_else(|| import_invalid("Model import admission is unavailable"))?;
        // Confirmed FIFO successors wait for this predecessor's release. A
        // hidden owner or quarantine supplies no equivalent execution proof.
        if !inventory.quarantines.is_empty()
            || inventory
                .hidden_admissions
                .values()
                .any(|hidden| &hidden.request.destination == destination)
            || inventory.queue_admissions.iter().any(|(id, other)| {
                id != &self.download_id
                    && &other.destination == destination
                    && other.position.ordinal <= admission.position.ordinal
            })
            || current.values().any(|other| {
                other.id != record.id
                    && other.workspace == record.workspace
                    && !matches!(
                        other.phase,
                        crate::acquisition::AcquisitionPhase::Adopted { .. }
                            | crate::acquisition::AcquisitionPhase::Withdrawn
                    )
            })
        {
            return Err(PumasError::DownloadRootBusy);
        }
        if !partial {
            self.acquisition.verify_receipts()?;
        }
        Ok(())
    }

    fn validate_binding(&self) -> Result<()> {
        self.acquisition.validate_binding()
    }

    fn validate_provenance(
        &self,
        download_id: &str,
        repo_id: &str,
        revision: &str,
        files: &[String],
    ) -> Result<()> {
        let manifest = &self.acquisition.record().manifest;
        let mut selected = manifest
            .files()
            .iter()
            .map(|file| file.logical_path().to_string())
            .collect::<Vec<_>>();
        let mut requested = files.to_vec();
        selected.sort();
        requested.sort();
        if download_id != self.download_id
            || selected != requested
            || manifest.source().provider() != "huggingface"
            || manifest.source().source_id() != repo_id
            || manifest.source().revision().value() != revision
        {
            return Err(import_invalid(
                "Model import provenance does not match its exact manifest",
            ));
        }
        Ok(())
    }
}

fn import_invalid(message: &str) -> PumasError {
    PumasError::Validation {
        field: "model_library.mutation".into(),
        message: message.into(),
    }
}

#[derive(Clone)]
pub(crate) struct LibraryMutationAuthority {
    tasks: RuntimeTasks,
    root: DownloadDestinationRoot,
    downloads: Arc<DownloadPersistence>,
}

impl LibraryMutationAuthority {
    pub(crate) fn new(
        library_root: &Path,
        tasks: RuntimeTasks,
        root: DownloadDestinationRoot,
        downloads: Arc<DownloadPersistence>,
    ) -> Result<Self> {
        let expected = DownloadDestinationRoot::open(library_root)?;
        if !root.same_physical_root(&expected) {
            return Err(authority_unavailable(
                "configured mutation root does not identify this model library",
            ));
        }
        Ok(Self {
            tasks,
            root,
            downloads,
        })
    }

    pub(crate) fn tasks(&self) -> RuntimeTasks {
        self.tasks.clone()
    }

    pub(crate) fn downloads(&self) -> Arc<DownloadPersistence> {
        self.downloads.clone()
    }

    pub(crate) fn root(&self) -> &DownloadDestinationRoot {
        &self.root
    }

    /// Resolve the exact receipt destination under the caller's already-held
    /// model-root grant. This observes metadata only and performs no repair.
    pub(crate) fn validate_hf_completion_destination(
        &self,
        model_dir: &Path,
        receipt: &HfCompletionReceipt,
        grant: &RootExecutionGrant,
    ) -> Result<DownloadRecoveryDestination> {
        grant.validate_root(&self.root)?;
        let destination = self.root.resolve(model_dir)?;
        let identity = destination.persisted_identity()?;
        if identity.library_root != receipt.workspace.root_identity
            || identity.relative_target != receipt.workspace.relative_target
            || identity != receipt.queue_admission.destination
        {
            return Err(import_invalid(
                "Completion receipt does not identify the held model destination",
            ));
        }
        let metadata = destination
            .read_model_metadata()?
            .ok_or_else(|| import_invalid("Completion receipt metadata is missing"))?;
        if metadata.import_publication.is_some() || destination.import_receipt_claimed()? {
            return Err(import_invalid(
                "Copied publication cannot settle managed HF completion",
            ));
        }
        if metadata.model_id.as_deref() != Some(receipt.model_id.as_str())
            || metadata.repo_id.as_deref() != Some(receipt.manifest.source().source_id())
        {
            return Err(import_invalid(
                "Completion receipt provenance does not match current model metadata",
            ));
        }
        if receipt.manifest.source().provider() != "huggingface" {
            return Err(import_invalid(
                "Completion receipt source provider is not Hugging Face",
            ));
        }
        if receipt.manifest.source().revision().strength()
            == crate::acquisition::RevisionStrength::Immutable
            && metadata.upstream_revision.as_deref()
                != Some(receipt.manifest.source().revision().value())
        {
            return Err(import_invalid(
                "Completion receipt revision does not match current model metadata",
            ));
        }
        Ok(destination)
    }

    /// Import admission is checked under native root exclusion, including
    /// idempotent imports whose indexing can still rewrite metadata.
    pub(crate) fn protect_import(
        &self,
        model_dir: &Path,
        context: crate::api::RuntimeTaskContext,
    ) -> Result<Arc<LibraryImportGuard>> {
        self.protect_import_noting(model_dir, context, &CustodyRefusal::default())
    }

    /// [`Self::protect_import`], recording in `refusal` the import's target
    /// when download custody, not a held root, refuses it.
    pub(crate) fn protect_import_noting(
        &self,
        model_dir: &Path,
        context: crate::api::RuntimeTaskContext,
        refusal: &CustodyRefusal,
    ) -> Result<Arc<LibraryImportGuard>> {
        let grant = Arc::new(self.root.try_acquire_execution_grant()?);
        self.protect_import_under_grant(model_dir, context, refusal, grant)
    }

    /// [`Self::protect_import_noting`] with a grant that the caller holds.
    pub(crate) fn protect_import_under_grant(
        &self,
        model_dir: &Path,
        context: crate::api::RuntimeTaskContext,
        refusal: &CustodyRefusal,
        grant: Arc<RootExecutionGrant>,
    ) -> Result<Arc<LibraryImportGuard>> {
        grant.validate_root(&self.root)?;
        let destination = self.root.resolve(model_dir)?;
        let identity = destination.persisted_identity()?;
        let target = [(
            destination.library_model_id().to_string(),
            model_dir.to_path_buf(),
        )];
        self.require_no_download_custody_noting(&[identity], &target, refusal)?;
        // Bind the existing directory now, rather than accepting a replacement
        // first encountered by a later metadata worker.
        destination.read_model_metadata()?;
        Ok(Arc::new(LibraryImportGuard {
            root: self.root.clone(),
            grant,
            destination,
            proof: None,
            partial: false,
            context: ImportEffectContext::Runtime(context),
        }))
    }

    pub(crate) fn protect_final_import(
        &self,
        model_dir: &Path,
        capability: ModelFinalImportCapability,
        context: crate::acquisition::task_custody::TaskContext,
    ) -> Result<Arc<LibraryImportGuard>> {
        self.protect_hf_import(model_dir, capability.0, false, context)
    }

    pub(crate) fn protect_partial_import(
        &self,
        model_dir: &Path,
        capability: ModelPartialImportCapability,
        context: crate::acquisition::task_custody::TaskContext,
    ) -> Result<Arc<LibraryImportGuard>> {
        self.protect_hf_import(model_dir, capability.0, true, context)
    }

    fn protect_hf_import(
        &self,
        model_dir: &Path,
        mut proof: ModelImportProof,
        partial: bool,
        context: crate::acquisition::task_custody::TaskContext,
    ) -> Result<Arc<LibraryImportGuard>> {
        proof.downloads = Some(self.downloads.clone());
        let grant = proof.grant.clone();
        grant.validate_root(&self.root)?;
        let destination = self.root.resolve(model_dir)?;
        proof.validate(&self.downloads, &destination.persisted_identity()?, partial)?;
        let metadata = destination.read_model_metadata()?;
        if metadata.is_some_and(|metadata| metadata.import_publication.is_some())
            || destination.import_receipt_claimed()?
        {
            return Err(import_invalid(
                "Managed HF import cannot replace copied-publication custody",
            ));
        }
        Ok(Arc::new(LibraryImportGuard {
            root: self.root.clone(),
            grant,
            destination,
            proof: Some(proof),
            partial,
            context: ImportEffectContext::Acquisition(context),
        }))
    }

    pub(crate) fn acquire(
        &self,
        index: &ModelIndex,
        targets: &[(String, PathBuf)],
    ) -> Result<LibraryMutationGuard> {
        self.acquire_noting(index, targets, &CustodyRefusal::default())
    }

    /// [`Self::acquire`], recording in `refusal` when download custody (not
    /// a held library root) refuses it.
    pub(crate) fn acquire_noting(
        &self,
        index: &ModelIndex,
        targets: &[(String, PathBuf)],
        refusal: &CustodyRefusal,
    ) -> Result<LibraryMutationGuard> {
        let grant = Arc::new(self.root.try_acquire_execution_grant()?);
        self.acquire_under_grant_noting(index, targets, grant, refusal)
    }

    /// [`Self::acquire_noting`] for a move of `source` to `target`. The same
    /// move may have failed before and left its claims, as v0.9 always did. If
    /// it moved nothing, they are taken over. This holds the library root, so
    /// they cannot belong to a move that still runs, here or in another process.
    pub(crate) fn acquire_move_noting(
        &self,
        index: &ModelIndex,
        targets: &[(String, PathBuf)],
        source: &DownloadRecoveryDestination,
        target: &DownloadRecoveryDestination,
        refusal: &CustodyRefusal,
    ) -> Result<LibraryMutationGuard> {
        let grant = Arc::new(self.root.try_acquire_execution_grant()?);
        let Some(claims) = claims_of_move_that_moved_nothing(index, source, target)? else {
            return self.acquire_under_grant_noting(index, targets, grant, refusal);
        };
        let identities = self.validate_targets(targets)?;
        self.require_no_download_custody_noting(&identities, targets, refusal)?;
        tracing::info!(
            "Taking over the claims of an earlier move of {} that moved nothing",
            source.library_model_id()
        );
        Ok(LibraryMutationGuard {
            index: Some(index.clone()),
            claims,
            _grant: grant,
            _deletion_execution: None,
            mutation_started: false,
        })
    }

    pub(crate) fn protect_metadata(
        &self,
        targets: &[(String, PathBuf)],
    ) -> Result<LibraryMutationGuard> {
        self.protect_metadata_noting(targets, &CustodyRefusal::default())
    }

    /// [`Self::protect_metadata`], recording in `refusal` when download
    /// custody (not a held library root) refuses it.
    pub(crate) fn protect_metadata_noting(
        &self,
        targets: &[(String, PathBuf)],
        refusal: &CustodyRefusal,
    ) -> Result<LibraryMutationGuard> {
        let grant = Arc::new(self.root.try_acquire_execution_grant()?);
        grant.validate_root(&self.root)?;
        let identities = self.validate_targets(targets)?;
        self.require_no_download_custody_noting(&identities, targets, refusal)?;
        Ok(Self::metadata_guard(grant))
    }

    /// The downloads that go to other volumes of the library and are not
    /// finished.
    pub(crate) fn pending_volume_downloads(
        &self,
    ) -> Result<Vec<crate::model_library::library::PendingVolumeDownload>> {
        let inventory = self.downloads.load_lifecycle_inventory_strict()?;
        Ok(inventory
            .downloads
            .iter()
            .filter_map(|download| {
                let volume = download.volume.as_ref()?;
                let admission = inventory.queue_admissions.get(&download.download_id)?;
                Some(crate::model_library::library::PendingVolumeDownload {
                    download_id: download.download_id.clone(),
                    model_id: volume.model_id.clone(),
                    volume_id: volume.volume_id.clone(),
                    folder: admission.destination.relative_target.clone(),
                    total_bytes: download.total_bytes,
                })
            })
            .collect())
    }

    /// Whether an unfinished download brings `model_id` to the main drive. It
    /// may not have made its folder yet.
    pub(crate) fn downloads_to_main_drive(&self, model_id: &str) -> Result<bool> {
        let inventory = self.downloads.load_lifecycle_inventory_strict()?;
        Ok(inventory
            .downloads
            .iter()
            .filter(|download| download.volume.is_none())
            .filter_map(|download| inventory.queue_admissions.get(&download.download_id))
            .any(|admission| {
                Path::new(&admission.destination.relative_target) == Path::new(model_id)
            }))
    }

    pub(crate) fn protect_metadata_under_grant(
        &self,
        targets: &[(String, PathBuf)],
        grant: Arc<RootExecutionGrant>,
    ) -> Result<LibraryMutationGuard> {
        grant.validate_root(&self.root)?;
        let identities = self.validate_targets(targets)?;
        self.require_no_download_custody(&identities)?;
        Ok(Self::metadata_guard(grant))
    }

    fn metadata_guard(grant: Arc<RootExecutionGrant>) -> LibraryMutationGuard {
        LibraryMutationGuard {
            index: None,
            claims: Vec::new(),
            _grant: grant,
            _deletion_execution: None,
            mutation_started: false,
        }
    }

    pub(crate) fn acquire_under_grant(
        &self,
        index: &ModelIndex,
        targets: &[(String, PathBuf)],
        grant: Arc<RootExecutionGrant>,
    ) -> Result<LibraryMutationGuard> {
        self.acquire_under_grant_noting(index, targets, grant, &CustodyRefusal::default())
    }

    pub(crate) fn acquire_under_grant_noting(
        &self,
        index: &ModelIndex,
        targets: &[(String, PathBuf)],
        grant: Arc<RootExecutionGrant>,
        refusal: &CustodyRefusal,
    ) -> Result<LibraryMutationGuard> {
        grant.validate_root(&self.root)?;
        let identities = self.validate_targets(targets)?;
        self.require_no_download_custody_noting(&identities, targets, refusal)?;

        let mut model_ids = targets
            .iter()
            .map(|(model_id, _)| model_id.clone())
            .collect::<Vec<_>>();
        model_ids.sort();
        model_ids.dedup();
        let mut claims = Vec::with_capacity(model_ids.len());
        for model_id in model_ids {
            let token = Uuid::new_v4();
            let claim = match index.claim_intent_model_deletion(&model_id, token) {
                Ok(claim) => claim,
                Err(error) => {
                    release_unstarted(index, &claims)?;
                    return Err(error);
                }
            };
            match claim {
                IntentDeletionClaimResult::Claimed => claims.push((model_id, token)),
                IntentDeletionClaimResult::Retained => {
                    release_unstarted(index, &claims)?;
                    return Err(PumasError::Validation {
                        field: "model_library.mutation".into(),
                        message: format!("Model {model_id} is retained by local intent"),
                    });
                }
                IntentDeletionClaimResult::Conflict | IntentDeletionClaimResult::AlreadyClaimed => {
                    release_unstarted(index, &claims)?;
                    return Err(PumasError::Validation {
                        field: "model_library.mutation".into(),
                        message: left_claim_reason(&model_id),
                    });
                }
            }
        }
        Ok(LibraryMutationGuard {
            index: Some(index.clone()),
            claims,
            _grant: grant,
            _deletion_execution: None,
            mutation_started: false,
        })
    }

    fn validate_targets(
        &self,
        targets: &[(String, PathBuf)],
    ) -> Result<Vec<PersistedDestinationIdentity>> {
        targets
            .iter()
            .map(|(model_id, path)| {
                let destination = self.root.resolve(path)?;
                if destination.library_model_id() != model_id.as_str() {
                    return Err(PumasError::Validation {
                        field: "model_library.mutation".into(),
                        message: format!(
                            "Mutation target identity mismatch: claimed {model_id}, resolved {}",
                            destination.library_model_id()
                        ),
                    });
                }
                destination.persisted_identity()
            })
            .collect()
    }

    fn require_no_download_custody_noting(
        &self,
        identities: &[PersistedDestinationIdentity],
        targets: &[(String, PathBuf)],
        refusal: &CustodyRefusal,
    ) -> Result<()> {
        let result = self.require_no_download_custody(identities);
        if matches!(result, Err(PumasError::DownloadRootBusy)) {
            refusal.note(targets);
        }
        result
    }

    /// For each of `deferrals` (the targets of one refused change), whether
    /// download custody holds any of them now: the check a mutation of them
    /// makes once it holds the library root. Reads the download store once.
    /// A deferral whose targets no longer resolve counts as released, so a
    /// pass retries it and reports what it meets.
    pub(crate) fn download_custody_holds_each(
        &self,
        deferrals: &[MutationTargets],
    ) -> Result<Vec<bool>> {
        let (inventory, acquisitions) = self.downloads.load_import_custody_strict(None)?;
        Ok(deferrals
            .iter()
            .map(|targets| {
                self.validate_targets(targets)
                    .is_ok_and(|identities| custody_refuses(&inventory, &acquisitions, &identities))
            })
            .collect())
    }

    /// Changes whenever this process publishes the download store, which
    /// holds every download custody record. Subscribe before checking
    /// custody, so a change in between is not missed.
    pub(crate) fn custody_change_signal(&self) -> tokio::sync::watch::Receiver<u64> {
        self.downloads.acquisition_store().change_signal()
    }

    fn require_no_download_custody(&self, targets: &[PersistedDestinationIdentity]) -> Result<()> {
        let (inventory, acquisitions) = self.downloads.load_import_custody_strict(None)?;
        if custody_refuses(&inventory, &acquisitions, targets) {
            return Err(PumasError::DownloadRootBusy);
        }
        Ok(())
    }
}

/// Whether the loaded download custody refuses changes to `targets`.
fn custody_refuses(
    inventory: &PersistedDownloadInventory,
    acquisitions: &std::collections::BTreeMap<Uuid, crate::acquisition::AcquisitionRecord>,
    targets: &[PersistedDestinationIdentity],
) -> bool {
    let queued = inventory
        .queue_admissions
        .values()
        .any(|admission| targets.contains(&admission.destination));
    let hidden = inventory
        .hidden_admissions
        .values()
        .any(|admission| targets.contains(&admission.request.destination));
    let acquiring = acquisitions.values().any(|record| {
        !matches!(
            record.phase,
            crate::acquisition::AcquisitionPhase::Adopted { .. }
                | crate::acquisition::AcquisitionPhase::Withdrawn
        ) && targets.iter().any(|target| {
            target.library_root == record.workspace.root_identity
                && target.relative_target == record.workspace.relative_target
        })
    });
    // Settled quarantine records do not retain a trustworthy destination
    // identity. Preserve all model bytes until explicit recovery resolves
    // that custody.
    queued
        || hidden
        || acquiring
        || !inventory.quarantines.is_empty()
        || inventory
            .unconfirmed_resolution_targets
            .iter()
            .any(|target| targets.contains(target))
}

/// One scoped import retains the existing exclusion and held destination.
/// This is an effect lease, not an owner or a persistent custody record.
pub(crate) struct LibraryImportGuard {
    root: DownloadDestinationRoot,
    grant: Arc<RootExecutionGrant>,
    destination: DownloadRecoveryDestination,
    proof: Option<ModelImportProof>,
    partial: bool,
    context: ImportEffectContext,
}

enum ImportEffectContext {
    Runtime(crate::api::RuntimeTaskContext),
    Acquisition(crate::acquisition::task_custody::TaskContext),
}

impl LibraryImportGuard {
    pub(crate) fn has_managed_final_import_proof(&self) -> bool {
        !self.partial && self.proof.is_some()
    }

    /// Resolve cancellation against managed import before any model publication
    /// effects begin. Once this succeeds, cancellation cannot report success
    /// while metadata/index effects are still being drained.
    pub(crate) async fn claim_final_import_completion(&self) -> Result<()> {
        if self.partial {
            return Err(import_invalid(
                "Partial import authority cannot claim final completion",
            ));
        }
        let completion_decision = self
            .proof
            .as_ref()
            .and_then(|proof| proof.completion_decision.as_ref())
            .ok_or_else(|| import_invalid("Managed HF completion decision is unavailable"))?;
        if completion_decision.claim_completion().await {
            Ok(())
        } else {
            Err(PumasError::DownloadCancelled)
        }
    }

    pub(crate) async fn run_blocking<T: Send + 'static>(
        self: &Arc<Self>,
        operation: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let guard = self.clone();
        let work = move || {
            let _guard = guard;
            work()
        };
        match &self.context {
            ImportEffectContext::Runtime(context) => context.run_blocking(operation, work).await,
            // HF registers the complete non-abortable importer future as one
            // TaskContext async effect. That owner awaits every worker join,
            // including after cancellation replaces the worker generation.
            // Re-registering children against the retired generation would
            // manufacture a failure while that already-admitted effect drains.
            ImportEffectContext::Acquisition(_context) => {
                tokio::task::spawn_blocking(work).await.map_err(|error| {
                    PumasError::Other(format!("Import effect observation failed: {error}"))
                })
            }
        }
    }

    pub(crate) fn validate(&self, path: &Path) -> Result<()> {
        self.held_destination(path)?.read_model_metadata()?;
        Ok(())
    }

    /// Borrow the original destination under this guard's grant. This validates
    /// physical binding independently of whether canonical JSON is readable.
    pub(crate) fn held_destination(&self, path: &Path) -> Result<&DownloadRecoveryDestination> {
        self.grant.validate_root(&self.root)?;
        if let Some(proof) = &self.proof {
            proof.validate_binding()?;
        }
        let current = self.root.resolve(path)?;
        if current.persisted_identity()? != self.destination.persisted_identity()? {
            return Err(PumasError::Validation {
                field: "model_library.mutation".into(),
                message: "Import effect does not identify its admitted destination".into(),
            });
        }
        if !self.destination.model_directory_exists()? {
            return Err(import_invalid("Admitted import destination is missing"));
        }
        Ok(&self.destination)
    }

    pub(crate) fn require_package_facts(&self) -> Result<()> {
        if self.partial {
            return Err(PumasError::Validation {
                field: "model_library.mutation".into(),
                message: "Partial metadata authority cannot resolve package facts".into(),
            });
        }
        Ok(())
    }

    pub(crate) fn read_metadata(
        &self,
        path: &Path,
    ) -> Result<Option<crate::models::ModelMetadata>> {
        self.validate(path)?;
        self.destination.read_model_metadata()
    }

    pub(crate) fn write_metadata(
        &self,
        path: &Path,
        metadata: &crate::models::ModelMetadata,
    ) -> Result<()> {
        self.validate(path)?;
        self.destination.write_model_metadata(metadata)
    }

    pub(crate) async fn publish_hf_completion_receipt(
        self: &Arc<Self>,
        library: &crate::model_library::ModelLibrary,
        model_id: &str,
        require_package_facts: bool,
    ) -> Result<HfCompletionReceipt> {
        if self.partial {
            return Err(import_invalid(
                "Partial import authority cannot issue a completion receipt",
            ));
        }
        let proof = self
            .proof
            .as_ref()
            .ok_or_else(|| import_invalid("Ordinary import authority cannot issue a receipt"))?;
        let destination = self.destination.clone();
        let guard = self.clone();
        let model_id_owned = model_id.to_string();
        self.run_blocking("publish durable HF completion metadata", move || {
            guard.validate(destination.display_path())?;
            let metadata = destination
                .read_model_metadata()?
                .ok_or_else(|| import_invalid("Completed import metadata is missing"))?;
            if metadata.model_id.as_deref() != Some(model_id_owned.as_str()) {
                return Err(import_invalid(
                    "Completed import metadata identifies another model",
                ));
            }
            let metadata_value = destination
                .read_model_metadata_value()?
                .ok_or_else(|| import_invalid("Completed import metadata is missing"))?;
            // Equality may have skipped a write during finalization. Re-publish
            // the exact observed JSON and require its durable publication outcome.
            destination.write_model_metadata_value(&metadata_value)
        })
        .await??;
        let outputs = library
            .hf_completion_output_proof(
                &self.destination,
                model_id,
                require_package_facts,
                self.grant.clone(),
            )
            .await?;
        if outputs.package_facts.is_some() != require_package_facts {
            return Err(import_invalid(
                "Completed import package-facts projection is incomplete",
            ));
        }
        let use_lease = match proof.acquisition.record().phase {
            crate::acquisition::AcquisitionPhase::Using { lease } => lease,
            _ => return Err(import_invalid("Completed import lease is no longer active")),
        };
        let downloads = proof
            .downloads
            .as_ref()
            .cloned()
            .ok_or_else(|| import_invalid("Managed HF store authority is unavailable"))?;
        let expected = proof.acquisition.record().clone();
        let download_id = proof.download_id.clone();
        let domain = proof.domain;
        let destination = self.destination.clone();
        let guard = self.clone();
        let model_id = model_id.to_string();
        self.run_blocking("publish managed HF completion receipt", move || {
            guard.validate(destination.display_path())?;
            let destination_identity = destination.persisted_identity()?;
            downloads.publish_hf_completion_receipt(HfCompletionReceiptRequest {
                expected: &expected,
                use_lease,
                download_id: &download_id,
                domain,
                destination: &destination_identity,
                model_id: &model_id,
                outputs,
            })
        })
        .await?
    }
}

pub(crate) struct LibraryMutationGuard {
    index: Option<ModelIndex>,
    claims: Vec<(String, Uuid)>,
    _grant: Arc<RootExecutionGrant>,
    _deletion_execution: Option<Arc<ModelDeletionExecution>>,
    mutation_started: bool,
}

impl LibraryMutationGuard {
    pub(crate) fn retain_deletion_execution(
        &mut self,
        execution: Option<Arc<ModelDeletionExecution>>,
    ) {
        self._deletion_execution = execution;
    }

    pub(crate) fn mark_started(&mut self) {
        self.mutation_started = true;
    }

    pub(crate) fn started(&self) -> bool {
        self.mutation_started
    }

    pub(crate) fn finish_success(self) -> Result<()> {
        match self.index {
            Some(index) => release_unstarted(&index, &self.claims),
            None => Ok(()),
        }
    }

    /// Release the claims of a change that did not start, or that changed
    /// nothing by what is on the disk. Kept claims would refuse every later
    /// change.
    pub(crate) fn finish_unchanged(self) -> Result<()> {
        self.finish_success()
    }

    pub(crate) fn finish_unstarted(self) -> Result<()> {
        if self.mutation_started {
            return Err(PumasError::Validation {
                field: "model_library.mutation".into(),
                message: "Cannot release deletion claims after mutation began".into(),
            });
        }
        match self.index {
            Some(index) => release_unstarted(&index, &self.claims),
            None => Ok(()),
        }
    }
}

/// Why nothing is changed at an ID with a claim that no running change owns.
pub(crate) fn left_claim_reason(model_id: &str) -> String {
    format!(
        "An earlier change of {model_id} did not finish and may be half done, so Pumas changes \
         nothing there"
    )
}

/// Both claims of an earlier move of `source` to `target`, if the disk shows
/// that it moved nothing. The caller holds the library root. A claim does not
/// say which change took it. A deletion takes only one of the two, a duplicate
/// cleanup takes one for each copy, and a move that got as far as the record
/// has written the new ID to it.
fn claims_of_move_that_moved_nothing(
    index: &ModelIndex,
    source: &DownloadRecoveryDestination,
    target: &DownloadRecoveryDestination,
) -> Result<Option<Vec<(String, Uuid)>>> {
    let (old_id, new_id) = (source.library_model_id(), target.library_model_id());
    let claims = index
        .list_intent_model_deletion_claims()?
        .into_iter()
        .filter(|claim| [&old_id, &new_id].contains(&&claim.model_id))
        .map(|claim| (claim.model_id, claim.claim_token))
        .collect::<Vec<_>>();
    let unmoved = claims.len() == 2
        && matches!(
            source.read_model_metadata(),
            Ok(Some(record)) if record.model_id.as_ref().is_none_or(|id| *id == old_id)
                && serde_json::to_value(&record)
                    .is_ok_and(|record| source.move_changed_nothing(target, &record))
        );
    Ok(unmoved.then_some(claims))
}

fn release_unstarted(index: &ModelIndex, claims: &[(String, Uuid)]) -> Result<()> {
    for (model_id, token) in claims {
        if !index.release_intent_model_deletion(model_id, *token)? {
            return Err(PumasError::Validation {
                field: "model_library.mutation".into(),
                message: format!("Deletion claim settlement failed for {model_id}"),
            });
        }
    }
    Ok(())
}

pub(crate) fn authority_unavailable(message: &str) -> PumasError {
    PumasError::Config {
        message: format!("Model library destructive authority unavailable: {message}"),
    }
}

/// The field of the refusal to change a model whose folder is another model's.
pub(crate) const ANOTHER_MODELS_FOLDER: &str = "model_library.folder";

/// Carry ordinary refusals as an owned result value so they do not poison the
/// runtime owner. Unexpected storage/effect failures remain owner failures.
pub(crate) fn owned_mutation_outcome<T>(result: Result<T>) -> Result<Result<T>> {
    match result {
        Err(error @ PumasError::DownloadRootBusy)
        | Err(error @ PumasError::ModelNotFound { .. }) => Ok(Err(error)),
        Err(PumasError::Validation { field, message })
            if field == "model_library.mutation" || field == ANOTHER_MODELS_FOLDER =>
        {
            Ok(Err(PumasError::Validation { field, message }))
        }
        // The model's volume is away or takes no change now.
        Err(error) if crate::model_library::library::is_volume_refusal(&error) => Ok(Err(error)),
        result => result.map(Ok),
    }
}

/// Filled where a change is refused: the targets download custody held when
/// it refused them. Both refusals surface as `DownloadRootBusy`, but only a
/// held library root is ended by the root's release; custody ends when its
/// download or recovery does. Empty when the change was not refused for
/// custody. Shared by clones, so a refusal inside owned work reaches its
/// caller.
#[derive(Clone, Debug, Default)]
pub(crate) struct CustodyRefusal(Arc<std::sync::Mutex<Option<MutationTargets>>>);

/// The models a mutation changes, each with its folder in the library.
pub(crate) type MutationTargets = Vec<(String, PathBuf)>;

impl CustodyRefusal {
    fn note(&self, targets: &[(String, PathBuf)]) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(targets.to_vec());
    }

    /// The targets download custody refused, if it refused the change.
    pub(crate) fn held_targets(&self) -> Option<MutationTargets> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
impl LibraryMutationAuthority {
    /// Record a download transferring into `model_id`'s folder, so the folder
    /// is in download custody until the returned acquisition settles.
    pub(crate) fn begin_transfer_into(&self, model_id: &str, path: &Path) -> Uuid {
        use crate::acquisition::{
            AcquisitionDemand, AcquisitionPhase, AcquisitionRecord, ArtifactFile, ArtifactManifest,
            ArtifactRevisionEvidence, ArtifactSourceIdentity, FileVerificationRequirement,
            RevisionStrength, WorkspaceIdentity,
        };
        let target = self
            .validate_targets(&[(model_id.to_string(), path.to_path_buf())])
            .unwrap()
            .remove(0);
        let operation = Uuid::new_v4();
        let record = AcquisitionRecord {
            id: operation,
            demand: AcquisitionDemand {
                consumer: "fixture.consumer".into(),
                // One demand per transfer, so several can be in flight.
                operation: format!("retained-demand-{operation}"),
            },
            manifest: ArtifactManifest::new(
                ArtifactSourceIdentity::new(
                    "fixture",
                    "object",
                    ArtifactRevisionEvidence::new(
                        "fixture.revision",
                        "v1",
                        RevisionStrength::Immutable,
                    )
                    .unwrap(),
                )
                .unwrap(),
                vec![ArtifactFile::new(
                    "weights.gguf",
                    "weights",
                    Some(4),
                    None,
                    FileVerificationRequirement::SizeAndImmutableRevision,
                )
                .unwrap()],
            )
            .unwrap(),
            workspace: WorkspaceIdentity {
                root_identity: target.library_root,
                relative_target: target.relative_target,
            },
            phase: AcquisitionPhase::Transferring,
            files: Vec::new(),
        };
        self.downloads
            .acquisition_store()
            .update_acquisitions(|records| {
                records.insert(operation, record);
                Ok(())
            })
            .unwrap();
        operation
    }

    /// Withdraw the transfer [`Self::begin_transfer_into`] recorded, ending
    /// its custody.
    pub(crate) fn end_transfer(&self, operation: Uuid) {
        Self::withdraw(&self.downloads.acquisition_store(), operation);
    }

    /// [`Self::end_transfer`] as another process would: through its own
    /// handle on the store, so this process gets no change signal.
    pub(crate) fn end_transfer_elsewhere(&self, operation: Uuid) {
        Self::withdraw(
            &self.downloads.acquisition_store().detached_for_test(),
            operation,
        );
    }

    fn withdraw(store: &crate::acquisition::store::AcquisitionStore, operation: Uuid) {
        store
            .update_acquisitions(|records| {
                records.get_mut(&operation).unwrap().phase =
                    crate::acquisition::AcquisitionPhase::Withdrawn;
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn completion_waits_for_cancellation_rollback() {
        let decision = super::DownloadCancellation::new();
        assert_eq!(decision.prepare_cancel(), Some(true));
        let completion = decision.claim_completion();
        tokio::pin!(completion);
        assert!(futures::poll!(&mut completion).is_pending());
        decision.abort_cancel(true);
        assert!(completion.await);
        assert_eq!(decision.prepare_cancel(), None);
        assert!(!decision.is_cancelled());
    }

    #[tokio::test]
    async fn completion_waits_for_committed_cancellation() {
        let decision = super::DownloadCancellation::new();
        assert_eq!(decision.prepare_cancel(), Some(true));
        let completion = decision.claim_completion();
        tokio::pin!(completion);
        assert!(futures::poll!(&mut completion).is_pending());
        assert!(decision.finish_cancel(true));
        assert!(!completion.await);
        assert!(decision.is_cancelled());
    }

    use super::*;

    #[tokio::test]
    async fn mutation_target_must_match_its_resolved_model_identity() {
        let temp = tempfile::TempDir::new().unwrap();
        let library_root = temp.path().join("library");
        std::fs::create_dir_all(library_root.join("llm/family/model")).unwrap();
        let authority = LibraryMutationAuthority::new(
            &library_root,
            RuntimeTasks::new(),
            DownloadDestinationRoot::open(&library_root).unwrap(),
            Arc::new(DownloadPersistence::new(&temp.path().join("downloads"))),
        )
        .unwrap();
        let index = ModelIndex::new(temp.path().join("models.db")).unwrap();

        let error = authority
            .acquire(
                &index,
                &[(
                    "llm/family/other".to_string(),
                    library_root.join("llm/family/model"),
                )],
            )
            .err()
            .expect("mismatched identity must be refused");

        assert!(matches!(
            error,
            PumasError::Validation { ref field, .. } if field == "model_library.mutation"
        ));
    }

    #[tokio::test]
    async fn canonical_acquisition_custody_blocks_model_mutation_until_withdrawal() {
        let temp = tempfile::TempDir::new().unwrap();
        let library_root = temp.path().join("library");
        let model = library_root.join("llm/family/model");
        std::fs::create_dir_all(&model).unwrap();
        let downloads = Arc::new(DownloadPersistence::new(temp.path()));
        let authority = LibraryMutationAuthority::new(
            &library_root,
            RuntimeTasks::new(),
            DownloadDestinationRoot::open(&library_root).unwrap(),
            downloads.clone(),
        )
        .unwrap();
        let targets = authority
            .validate_targets(&[("llm/family/model".into(), model.clone())])
            .unwrap();
        let claim = [("llm/family/model".to_string(), model.clone())];
        authority.require_no_download_custody(&targets).unwrap();
        assert_eq!(
            authority
                .download_custody_holds_each(&[claim.to_vec()])
                .unwrap(),
            [false]
        );
        let mut changed = authority.custody_change_signal();
        let operation = authority.begin_transfer_into("llm/family/model", &model);
        assert!(
            changed.has_changed().unwrap(),
            "custody changes are signalled"
        );
        changed.mark_unchanged();
        assert!(matches!(
            authority.require_no_download_custody(&targets),
            Err(PumasError::DownloadRootBusy)
        ));
        assert_eq!(
            authority
                .download_custody_holds_each(&[claim.to_vec()])
                .unwrap(),
            [true]
        );
        // The refusal is recorded as custody's, with the targets it held.
        let refusal = CustodyRefusal::default();
        assert!(matches!(
            authority.protect_metadata_noting(&claim, &refusal),
            Err(PumasError::DownloadRootBusy)
        ));
        assert_eq!(refusal.held_targets(), Some(claim.to_vec()));
        // A held root refuses before custody is consulted, so nothing is noted.
        let grant = authority.root().try_acquire_execution_grant().unwrap();
        let refusal = CustodyRefusal::default();
        assert!(matches!(
            authority.protect_metadata_noting(&claim, &refusal),
            Err(PumasError::DownloadRootBusy)
        ));
        assert_eq!(refusal.held_targets(), None);
        drop(grant);
        authority.end_transfer(operation);
        assert!(changed.has_changed().unwrap());
        authority.require_no_download_custody(&targets).unwrap();
        assert_eq!(
            authority
                .download_custody_holds_each(&[claim.to_vec()])
                .unwrap(),
            [false]
        );
    }
}
