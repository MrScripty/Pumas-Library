//! Saving the images, video and audio a model card embeds with the model.
//!
//! It runs once after a model is downloaded or imported, in the background,
//! and as a step of the companion backfill a person starts. It never runs by
//! itself over models that are already in the library.

use super::companion_files::{acquire_root_grant, stage_names, RootWait};
use crate::model_library::card_media::{
    place_card_media, plan_card_media, probe_media, receive_media, CardMediaLimits, CardMediaPlan,
    CardSource, MediaBudget, StagedMedia, WantedMedia,
};
use crate::model_library::companion_files::scan_companions;
use crate::model_library::library_activity::{begin_on, LibraryActivity};
use crate::model_library::model_card::CardRepository;
use crate::model_library::{
    DownloadRecoveryDestination, HuggingFaceClient, ModelLibrary, HF_HUB_BASE,
};
use crate::models::{CardMediaFile, CardMediaReport, CardMediaSkip};
use crate::network::{FetchRefusal, HubAccess, PublicFetcher};
use crate::{PumasApi, PumasError, Result};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

const SETTINGS_FILE: &str = "card-media-settings.json";

/// Name prefix of card media stages, after the import-stage prefix.
const CARD_MEDIA_STAGE_PREFIX: &str = "card-media-";

/// The card media setting: what is saved, and what a new install starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardMediaSettings {
    pub limits: CardMediaLimits,
    pub defaults: CardMediaLimits,
}

/// A card that is about to be stored: a dry run's view of the model.
pub(super) struct ArrivingCompanions {
    /// The card's path and text, when it is among them.
    pub card: Option<(String, String)>,
    /// Paths of every companion about to be stored.
    pub paths: BTreeSet<String>,
}

pub(crate) struct CardMediaService {
    pub(super) settings_path: PathBuf,
    /// Serializes changes to the settings file.
    settings_change: tokio::sync::Mutex<()>,
    queue: mpsc::UnboundedSender<String>,
    /// One model at a time, so a card is never fetched twice at once.
    running: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pub(crate) fixtures: std::sync::Mutex<Vec<std::net::SocketAddr>>,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| PumasError::Other(format!("Card media task failed: {error}")))?
}

impl CardMediaService {
    /// The service and the queue its background worker reads.
    fn new(launcher_data: &Path) -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (queue, receiver) = mpsc::unbounded_channel();
        let service = Self {
            settings_path: launcher_data.join("metadata").join(SETTINGS_FILE),
            settings_change: tokio::sync::Mutex::new(()),
            queue,
            running: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            fixtures: std::sync::Mutex::default(),
        };
        (Arc::new(service), receiver)
    }

    /// Save a newly imported or downloaded model's card media soon. The
    /// import is already complete and does not wait for it.
    fn enqueue(&self, model_id: &str) {
        // Closed only when the worker stopped with the library.
        let _ = self.queue.send(model_id.to_owned());
    }

    async fn settings(&self) -> Result<CardMediaSettings> {
        let path = self.settings_path.clone();
        let saved =
            blocking(move || crate::metadata::atomic_read_json::<CardMediaLimits>(&path)).await?;
        let defaults = CardMediaLimits::default();
        Ok(CardMediaSettings {
            limits: saved.unwrap_or(defaults),
            defaults,
        })
    }

    /// Remove what a run cut short by the last shutdown left behind.
    async fn remove_abandoned_stages(&self, library: &Arc<ModelLibrary>) -> Result<()> {
        let _running = self.running.lock().await;
        let authority = library.mutation_authority()?;
        let root = library.library_root().to_path_buf();
        blocking(move || {
            for name in stage_names(&root, CARD_MEDIA_STAGE_PREFIX)? {
                if let Some(stage) = authority.root().open_named_import_stage(&name, false)? {
                    stage.remove_model_directory_all()?;
                }
            }
            Ok(())
        })
        .await
    }

    async fn set_limits(&self, limits: CardMediaLimits) -> Result<CardMediaSettings> {
        let _changing = self.settings_change.lock().await;
        let path = self.settings_path.clone();
        blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            crate::metadata::atomic_write_json(&path, &limits, false)
        })
        .await?;
        self.settings().await
    }

    fn fetcher(&self, hub: HubAccess) -> Result<PublicFetcher> {
        #[cfg(test)]
        {
            let fixtures = self.fixtures.lock().unwrap().clone();
            Ok(PublicFetcher::with_fixtures(hub, fixtures))
        }
        #[cfg(not(test))]
        PublicFetcher::new(hub)
    }

    /// Fetch what one model's card embeds and does not have, and store it
    /// with the model; with `dry_run`, only ask each server for the file's
    /// type and size. Never fails: the report says what went wrong.
    pub(super) async fn save(
        &self,
        library: &Arc<ModelLibrary>,
        client: Option<&HuggingFaceClient>,
        model_id: &str,
        arriving: Option<ArrivingCompanions>,
        dry_run: bool,
    ) -> CardMediaReport {
        let mut report = CardMediaReport::default();
        if let Err(error) = self
            .save_into(library, client, model_id, arriving, dry_run, &mut report)
            .await
        {
            report.message = Some(error.to_string());
            if !dry_run {
                // Nothing was stored unless everything was.
                report.files.clear();
            }
        }
        report.total_bytes = report
            .files
            .iter()
            .filter_map(|file| file.size_bytes)
            .fold(0, u64::saturating_add);
        report.unknown_size_files = report
            .files
            .iter()
            .filter(|file| file.size_bytes.is_none())
            .count();
        report
    }

    async fn save_into(
        &self,
        library: &Arc<ModelLibrary>,
        client: Option<&HuggingFaceClient>,
        model_id: &str,
        arriving: Option<ArrivingCompanions>,
        dry_run: bool,
        report: &mut CardMediaReport,
    ) -> Result<()> {
        let _running = self.running.lock().await;
        let model_dir = library.library_root().join(model_id);
        let hub = match client {
            Some(client) => client.hub_access().await?,
            None => HubAccess::anonymous(HF_HUB_BASE)?,
        };
        let mut plan = {
            let library = library.clone();
            let model_dir = model_dir.clone();
            let hub = hub.base.clone();
            blocking(move || plan_for(&library, &model_dir, hub.as_str(), arriving)).await?
        };
        report.stored_files = plan.present;
        for skipped in std::mem::take(&mut plan.skipped) {
            report
                .skipped
                .push(skip(skipped.reference, skipped.url, skipped.refusal));
        }
        if plan.wanted.is_empty() && (dry_run || !plan.outdated) {
            return Ok(());
        }
        let limits = self.settings().await?.limits;
        if limits.max_bytes == 0 && !plan.wanted.is_empty() {
            return Err(PumasError::Validation {
                field: "card_media".into(),
                message: "Saving card media is turned off in the card media setting".into(),
            });
        }
        let fetcher = self.fetcher(hub)?;
        let mut budget = MediaBudget::new(limits, &plan);
        let wanted = std::mem::take(&mut plan.wanted);
        if dry_run {
            probe_all(&fetcher, wanted, &mut budget, report).await;
            return Ok(());
        }

        let stage = open_stage(library, model_id).await?;
        let outcomes =
            receive_all(&fetcher, wanted, stage.display_path(), &mut budget, report).await;
        let placed = place(library, model_id, &model_dir, &stage, plan, outcomes).await;
        let removed = blocking(move || stage.remove_model_directory_all()).await;
        if let Err(error) = removed {
            tracing::warn!("Failed to remove a card media stage: {error}");
        }
        placed
    }
}

fn skip(reference: String, url: Option<String>, refusal: FetchRefusal) -> CardMediaSkip {
    CardMediaSkip {
        reference,
        url,
        code: refusal.code,
        message: refusal.message,
    }
}

/// Plan from the stored card, or from the one a dry run says is arriving.
/// Blocking.
fn plan_for(
    library: &ModelLibrary,
    model_dir: &Path,
    hub: &str,
    arriving: Option<ArrivingCompanions>,
) -> Result<CardMediaPlan> {
    let (arriving_card, arriving_paths) = arriving
        .map(|arriving| (arriving.card, arriving.paths))
        .unwrap_or_default();
    let card = match arriving_card {
        Some(card) => Some(card),
        None => scan_companions(model_dir)?
            .model_card()
            .map(|card| {
                std::fs::read(model_dir.join(&card.path)).map(|content| {
                    (
                        card.path.clone(),
                        String::from_utf8_lossy(&content).into_owned(),
                    )
                })
            })
            .transpose()?,
    };
    let Some((path, content)) = card else {
        return Ok(CardMediaPlan::default());
    };
    let metadata = library.load_metadata(model_dir)?.unwrap_or_default();
    let repository = CardRepository::of(&metadata, hub);
    plan_card_media(
        model_dir,
        &CardSource {
            path: &path,
            content: &content,
            repository: repository.as_ref(),
            arriving: &arriving_paths,
        },
    )
}

async fn probe_all(
    fetcher: &PublicFetcher,
    wanted: Vec<WantedMedia>,
    budget: &mut MediaBudget,
    report: &mut CardMediaReport,
) {
    // Group by group, so a limit that is reached stops the requests too.
    for group in wanted.chunks(crate::config::NetworkConfig::HF_METADATA_REQUEST_CONCURRENCY) {
        let left = *budget;
        let probes = group
            .iter()
            .map(|wanted| probe_media(fetcher, wanted, left));
        for (wanted, probed) in group.iter().zip(futures::future::join_all(probes).await) {
            let url = wanted.url.to_string();
            // A file of unknown size takes a place, and its bytes when received.
            let fits = probed
                .and_then(|probed| budget.take(probed.size_bytes.unwrap_or(0)).map(|()| probed));
            match fits {
                Ok(probed) => report.files.push(CardMediaFile {
                    reference: wanted.reference.clone(),
                    url,
                    size_bytes: probed.size_bytes,
                    media_type: probed.media_type.to_owned(),
                }),
                Err(refusal) => {
                    budget.fail(0);
                    report
                        .skipped
                        .push(skip(wanted.reference.clone(), Some(url), refusal));
                }
            }
        }
    }
}

type Outcome = (WantedMedia, std::result::Result<StagedMedia, FetchRefusal>);

async fn receive_all(
    fetcher: &PublicFetcher,
    wanted: Vec<WantedMedia>,
    stage: &Path,
    budget: &mut MediaBudget,
    report: &mut CardMediaReport,
) -> Vec<Outcome> {
    let mut outcomes = Vec::with_capacity(wanted.len());
    for wanted in wanted {
        let received = receive_media(fetcher, &wanted, stage, budget).await;
        let url = wanted.url.to_string();
        match &received {
            Ok(staged) => report.files.push(CardMediaFile {
                reference: wanted.reference.clone(),
                url,
                size_bytes: Some(staged.size_bytes),
                media_type: staged.media_type.to_owned(),
            }),
            Err(refusal) => {
                report
                    .skipped
                    .push(skip(wanted.reference.clone(), Some(url), refusal.clone()));
            }
        }
        outcomes.push((wanted, received));
    }
    outcomes
}

/// A new private stage for one model. One left by a run that was cut short is
/// removed first; nothing in it can be resumed.
async fn open_stage(
    library: &Arc<ModelLibrary>,
    model_id: &str,
) -> Result<DownloadRecoveryDestination> {
    let authority = library.mutation_authority()?;
    let name = format!(
        "{CARD_MEDIA_STAGE_PREFIX}{}",
        &hex::encode(Sha256::digest(model_id.as_bytes()))[..16]
    );
    blocking(move || {
        if let Some(abandoned) = authority.root().open_named_import_stage(&name, false)? {
            abandoned.remove_model_directory_all()?;
        }
        authority
            .root()
            .open_named_import_stage(&name, true)?
            .ok_or_else(|| PumasError::Other("The card media stage was not created".into()))
    })
    .await
}

/// Store the received files under the model's guard, waiting for another
/// library change to finish first.
async fn place(
    library: &Arc<ModelLibrary>,
    model_id: &str,
    model_dir: &Path,
    stage: &DownloadRecoveryDestination,
    plan: CardMediaPlan,
    outcomes: Vec<Outcome>,
) -> Result<()> {
    let wait = RootWait::from_config()?;
    let authority = library.mutation_authority()?;
    let (grant, _) = acquire_root_grant(authority.root(), &wait).await;
    let grant = grant?;
    let library = library.clone();
    let target = [(model_id.to_string(), model_dir.to_path_buf())];
    let model_dir = model_dir.to_path_buf();
    let stage = stage.display_path().to_path_buf();
    blocking(move || {
        let mut guard = authority.protect_metadata_under_grant(&target, Arc::new(grant))?;
        guard.mark_started();
        // Not an external change for the watcher to reconcile.
        library.notify_owned_model_write(&model_dir);
        let placed = place_card_media(&model_dir, &stage, plan, outcomes);
        library.notify_owned_model_write(&model_dir);
        placed?;
        guard.finish_success()
    })
    .await
}

/// The card media service of a library: each model that `library` reports as
/// imported or downloaded has its media saved by one task that `tasks` owns
/// and stops.
pub(crate) fn start(
    launcher_data: &Path,
    library: &Arc<ModelLibrary>,
    client: Option<Arc<HuggingFaceClient>>,
    tasks: &crate::api::RuntimeTasks,
) -> Arc<CardMediaService> {
    let (service, queue) = CardMediaService::new(launcher_data);
    let queued = service.clone();
    library.set_model_imported_notifier(Arc::new(move |model_id| queued.enqueue(model_id)));
    tasks.spawn(run(service.clone(), queue, library.clone(), client));
    service
}

/// Save the card media of each queued model, until the library closes.
async fn run(
    service: Arc<CardMediaService>,
    mut queue: mpsc::UnboundedReceiver<String>,
    library: Arc<ModelLibrary>,
    client: Option<Arc<HuggingFaceClient>>,
) {
    if let Err(error) = service.remove_abandoned_stages(&library).await {
        tracing::warn!("Unfinished card media transfers were not removed: {error}");
    }
    while let Some(model_id) = queue.recv().await {
        // Moved or deleted since: nothing to do.
        if !matches!(library.get_model(&model_id).await, Ok(Some(_))) {
            continue;
        }
        let _activity = begin_on(LibraryActivity::CompanionBackfill, &library);
        let report = service
            .save(&library, client.as_deref(), &model_id, None, false)
            .await;
        if let Some(message) = &report.message {
            tracing::warn!("The card media of {model_id} was not saved: {message}");
        } else if !report.files.is_empty() || !report.skipped.is_empty() {
            tracing::info!(
                "Saved {} card media files ({} bytes) of {model_id}; {} could not be saved",
                report.files.len(),
                report.total_bytes,
                report.skipped.len()
            );
        }
    }
}

impl PumasApi {
    /// How much card media each model may store, and the defaults.
    pub async fn get_card_media_settings(&self) -> Result<CardMediaSettings> {
        self.try_primary()?.card_media.settings().await
    }

    /// Change how much card media each model may store. Media already stored
    /// stays; the next fetch keeps to the new limits.
    pub async fn set_card_media_settings(
        &self,
        limits: CardMediaLimits,
    ) -> Result<CardMediaSettings> {
        self.try_primary()?.card_media.set_limits(limits).await
    }
}
