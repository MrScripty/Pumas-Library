//! The last answer each owned runtime session gave to a read-only probe
//! (Basalt `/health`, llama.cpp `/props` and `/v1/models`, Torch handshake
//! and slots, trellis.cpp `/health`).
//!
//! A runtime that is busy generating may answer a probe late or not at all.
//! That makes it busy, not gone: whether a session is gone is decided by its
//! process and listener ownership, which callers check around every probe.
//! So a probe that goes unanswered falls back to the last answer of the same
//! session instead of erasing what the loaded model can do. Answers belong to
//! one owned session (profile, launch generation and PID); a new session is
//! never described by an old session's answer.
//!
//! Probes of one session and question are coalesced. No new probe starts
//! within one budget of the last one, answered or not. A caller that arrives
//! while a probe is in flight takes the session's last answer at once; only
//! when there is none yet does it wait for that probe's outcome. So while a
//! runtime is busy, only the caller that probes waits, at most one budget.
use pumas_library::models::RuntimeProfileId;
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// The session and question a cached answer belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProbeKey {
    profile: RuntimeProfileId,
    generation: u64,
    pid: Option<u32>,
    /// What was asked, such as the model a `/props` query names.
    question: String,
}

impl ProbeKey {
    pub(crate) fn new(
        profile: &RuntimeProfileId,
        session: &OwnedRuntimeProfileObservation,
        question: impl Into<String>,
    ) -> Self {
        Self {
            profile: profile.clone(),
            generation: session.generation,
            pid: session.pid,
            question: question.into(),
        }
    }
}

struct Answer<T> {
    value: T,
    at: Instant,
}

/// One session's answers to one question.
struct Record<T> {
    /// The last answer the runtime gave.
    answer: Option<Answer<T>>,
    /// When the last probe ended, answered or not.
    probed: Option<Instant>,
}

impl<T> Default for Record<T> {
    fn default() -> Self {
        Self {
            answer: None,
            probed: None,
        }
    }
}

impl<T: Clone> Record<T> {
    fn outcome(&self, fresh: Provenance) -> Option<(T, Provenance)> {
        let answer = self.answer.as_ref()?;
        let provenance = if Some(answer.at) == self.probed {
            fresh
        } else {
            Provenance::Retained
        };
        Some((answer.value.clone(), provenance))
    }
}

impl<T: Clone> Record<T> {
    /// The outcome when this record already decides the caller's answer: a
    /// probe ended after the caller arrived, or one ended less than `again`
    /// ago.
    fn settled(&self, arrived: Instant, again: Duration) -> Option<Option<(T, Provenance)>> {
        let probed = self.probed?;
        if probed >= arrived {
            return Some(self.outcome(Provenance::Answered));
        }
        (probed.elapsed() < again).then(|| self.outcome(Provenance::Recent))
    }

    fn retained(&self) -> Option<(T, Provenance)> {
        let answer = self.answer.as_ref()?;
        Some((answer.value.clone(), Provenance::Retained))
    }
}

/// One session's question: its record, and the lock one probe holds.
struct SlotState<T> {
    record: Mutex<Record<T>>,
    probing: tokio::sync::Mutex<()>,
}

impl<T> Default for SlotState<T> {
    fn default() -> Self {
        Self {
            record: Mutex::new(Record::default()),
            probing: tokio::sync::Mutex::new(()),
        }
    }
}

type Slot<T> = Arc<SlotState<T>>;

/// The load state and serving settings an answer describes. An answer given
/// while the model was loading never describes it once loaded, and a reload
/// with other settings is asked again; one with the same settings is
/// described by the same answer.
pub(crate) fn served_settings(served: &pumas_library::models::ServedModelStatus) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        served.load_state,
        served.context_size,
        served.gpu_layers,
        served.device_mode,
        served.device_id,
        served.tensor_split
    )
}

/// The probe caches of the owned runtime sessions this server describes.
#[derive(Default)]
pub(crate) struct RuntimeProbes {
    /// Basalt `/health`; `None` records an answer that was not a health
    /// document (a refusal or unreadable body).
    pub(crate) basalt_health: ProbeCache<Option<super::serving_basalt::BasaltHealth>>,
    /// llama.cpp `/v1/models` and `/props` documents, keyed by URL and query;
    /// `None` records a refusal or unreadable document.
    pub(crate) llama_cpp: ProbeCache<Option<serde_json::Value>>,
    /// trellis.cpp `/health`.
    pub(crate) trellis_health: ProbeCache<bool>,
    /// Torch handshake and ready-slot checks (the ready slot found), keyed by
    /// model, work and load.
    pub(crate) torch: ProbeCache<
        Result<pumas_app_manager::ModelSlot, super::openai_gateway::TorchLiveCheckError>,
    >,
}

/// Last answers per owned session, for one kind of probe.
pub(crate) struct ProbeCache<T> {
    slots: Mutex<HashMap<ProbeKey, Slot<T>>>,
}

impl<T> Default for ProbeCache<T> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

/// Where an answer came from; the caller decides nothing from it, but tests
/// and diagnostics can tell a fresh answer from a retained one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provenance {
    /// The runtime answered this probe (or one that was in flight).
    Answered,
    /// Reused without asking: answered less than one probe budget ago.
    Recent,
    /// The runtime did not answer; this is the session's last answer.
    Retained,
}

/// How long one probe may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProbeBudget {
    /// While the session has no answer yet: nothing could stand in for one,
    /// so the probe may take as long as a direct status read would.
    pub(crate) first: Duration,
    /// Once it has one: past this the session's last answer is used. It is
    /// also the window in which a probe is not repeated.
    pub(crate) again: Duration,
}

impl From<Duration> for ProbeBudget {
    fn from(budget: Duration) -> Self {
        Self {
            first: budget,
            again: budget,
        }
    }
}

impl<T: Clone> ProbeCache<T> {
    /// The session's answer to `key`. `probe` asks the runtime, bounded by
    /// `budget`; `None` from it means no usable answer arrived in time.
    pub(crate) async fn answer<F>(
        &self,
        key: ProbeKey,
        budget: impl Into<ProbeBudget>,
        probe: F,
    ) -> Option<(T, Provenance)>
    where
        F: Future<Output = Option<T>>,
    {
        let ProbeBudget { first, again } = budget.into();
        let arrived = Instant::now();
        let slot = self.slot(&key);
        let record = || slot.record.lock().expect("runtime probe record poisoned");
        // Held across the probe on purpose: one probe per session and
        // question at a time, bounded by its budget. Nothing else waits on it
        // while the session has an answer to stand in.
        if let Some(settled) = record().settled(arrived, again) {
            return settled;
        }
        let _probing = match slot.probing.try_lock() {
            Ok(probing) => probing,
            Err(_) => {
                if let Some(retained) = record().retained() {
                    return Some(retained);
                }
                // No answer yet: wait for the probe in flight, and keep the
                // lock it hands over. If that probe was abandoned (its caller
                // went away), this caller probes instead.
                slot.probing.lock().await
            }
        };
        // A probe may have ended between the check and taking the lock.
        if let Some(settled) = record().settled(arrived, again) {
            return settled;
        }
        let budget = if record().answer.is_some() {
            again
        } else {
            first
        };
        let answer = tokio::time::timeout(budget, probe).await.ok().flatten();
        let now = Instant::now();
        let mut record = record();
        record.probed = Some(now);
        if let Some(value) = answer {
            record.answer = Some(Answer { value, at: now });
        }
        record.outcome(Provenance::Answered)
    }

    fn slot(&self, key: &ProbeKey) -> Slot<T> {
        let mut slots = self.slots.lock().expect("runtime probe cache poisoned");
        if let Some(slot) = slots.get(key) {
            return slot.clone();
        }
        // A profile's earlier launches can never be asked again. A caller
        // still holding an older observation never evicts a newer launch.
        slots.retain(|other, _| other.profile != key.profile || other.generation >= key.generation);
        slots.entry(key.clone()).or_default().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumas_library::models::{RuntimeEndpointUrl, RuntimeLifecycleState};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn session(generation: u64, pid: u32) -> OwnedRuntimeProfileObservation {
        OwnedRuntimeProfileObservation {
            generation,
            pid: Some(pid),
            state: RuntimeLifecycleState::Running,
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:9").unwrap(),
            model_path: None,
            context_size: None,
        }
    }

    fn key(generation: u64) -> ProbeKey {
        ProbeKey::new(
            &RuntimeProfileId::parse("basalt-profile").unwrap(),
            &session(generation, 42),
            "health",
        )
    }

    const BUDGET: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn an_unanswered_probe_keeps_the_sessions_last_answer() {
        let cache = ProbeCache::<u32>::default();
        assert_eq!(
            cache.answer(key(1), BUDGET, async { Some(7) }).await,
            Some((7, Provenance::Answered))
        );
        tokio::time::sleep(BUDGET * 2).await;
        // Busy: the runtime does not answer within the budget.
        let busy = cache
            .answer(key(1), BUDGET, std::future::pending::<Option<u32>>())
            .await;
        assert_eq!(busy, Some((7, Provenance::Retained)));
        // Within one budget of that probe nobody asks the busy runtime again.
        let started = Instant::now();
        assert_eq!(
            cache
                .answer(key(1), BUDGET, std::future::pending::<Option<u32>>())
                .await,
            Some((7, Provenance::Retained))
        );
        assert!(started.elapsed() < BUDGET);
        // No usable answer (a timeout, or `None` from the probe) is retained.
        tokio::time::sleep(BUDGET * 2).await;
        assert_eq!(
            cache.answer(key(1), BUDGET, async { None }).await,
            Some((7, Provenance::Retained))
        );
    }

    #[tokio::test]
    async fn a_first_probe_may_take_longer_than_a_repeated_one() {
        let cache = ProbeCache::<u32>::default();
        let budget = ProbeBudget {
            first: BUDGET * 4,
            again: BUDGET,
        };
        let slow = |value| async move {
            tokio::time::sleep(BUDGET * 2).await;
            Some(value)
        };
        // No answer to fall back on: the slow first answer is awaited.
        assert_eq!(
            cache.answer(key(1), budget, slow(1)).await,
            Some((1, Provenance::Answered))
        );
        tokio::time::sleep(BUDGET * 2).await;
        // Now the last answer stands in for a slow one.
        assert_eq!(
            cache.answer(key(1), budget, slow(2)).await,
            Some((1, Provenance::Retained))
        );
    }

    #[tokio::test]
    async fn callers_do_not_wait_for_a_busy_probe_when_an_answer_stands_in() {
        let cache = Arc::new(ProbeCache::<u32>::default());
        const BUDGET: Duration = Duration::from_millis(400);
        cache.answer(key(1), BUDGET, async { Some(7) }).await;
        tokio::time::sleep(BUDGET * 2).await;
        // One caller probes a busy runtime and waits its budget...
        let prober = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .answer(key(1), BUDGET, std::future::pending::<Option<u32>>())
                    .await
            }
        });
        tokio::time::sleep(BUDGET / 4).await;
        // ...the others take the last answer at once.
        let started = Instant::now();
        assert_eq!(
            cache
                .answer(key(1), BUDGET, std::future::pending::<Option<u32>>())
                .await,
            Some((7, Provenance::Retained))
        );
        assert!(started.elapsed() < BUDGET / 2, "{:?}", started.elapsed());
        assert_eq!(prober.await.unwrap(), Some((7, Provenance::Retained)));
    }

    #[tokio::test]
    async fn waiters_probe_themselves_when_the_first_probe_is_abandoned() {
        let cache = Arc::new(ProbeCache::<u32>::default());
        let budget = Duration::from_secs(5);
        let abandoned = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .answer(key(1), budget, std::future::pending::<Option<u32>>())
                    .await
            }
        });
        tokio::time::sleep(BUDGET).await;
        let waiters: Vec<_> = (0..3)
            .map(|value| {
                let cache = cache.clone();
                tokio::spawn(async move {
                    cache
                        .answer(key(1), budget, async move { Some(value) })
                        .await
                })
            })
            .collect();
        tokio::time::sleep(BUDGET).await;
        // The first caller goes away mid-probe.
        abandoned.abort();
        let answers = tokio::time::timeout(Duration::from_secs(2), async {
            futures::future::join_all(waiters).await
        })
        .await
        .expect("waiters must not wedge on an abandoned probe");
        assert!(answers.into_iter().all(|answer| answer
            .unwrap()
            .is_some_and(|(_, p)| p == Provenance::Answered)));
    }

    #[tokio::test]
    async fn an_older_observation_does_not_evict_a_newer_launch() {
        let cache = ProbeCache::<u32>::default();
        cache.answer(key(2), BUDGET, async { Some(2) }).await;
        cache.answer(key(1), BUDGET, async { Some(1) }).await;
        tokio::time::sleep(BUDGET * 2).await;
        assert_eq!(
            cache.answer(key(2), BUDGET, async { None }).await,
            Some((2, Provenance::Retained))
        );
    }

    #[tokio::test]
    async fn a_new_session_is_never_described_by_an_old_answer() {
        let cache = ProbeCache::<u32>::default();
        cache.answer(key(1), BUDGET, async { Some(7) }).await;
        assert_eq!(cache.answer(key(2), BUDGET, async { None }).await, None);
        // The earlier generation's slot is gone once the new one is asked.
        assert_eq!(cache.slots.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn concurrent_and_recent_callers_share_one_probe() {
        let cache = Arc::new(ProbeCache::<u32>::default());
        let probes = Arc::new(AtomicUsize::new(0));
        let ask = |cache: Arc<ProbeCache<u32>>, probes: Arc<AtomicUsize>| async move {
            cache
                .answer(key(1), Duration::from_secs(5), async move {
                    probes.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Some(1)
                })
                .await
        };
        let answers = futures::future::join_all(
            (0..16).map(|_| tokio::spawn(ask(cache.clone(), probes.clone()))),
        )
        .await;
        assert!(answers
            .into_iter()
            .all(|answer| answer.unwrap().is_some_and(|(value, _)| value == 1)));
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert_eq!(
            ask(cache.clone(), probes.clone()).await.map(|(_, p)| p),
            Some(Provenance::Recent)
        );
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_answer_about_a_loading_model_does_not_describe_it_once_loaded() {
        use pumas_library::models::{
            RuntimeDeviceMode, RuntimeProfileId, RuntimeProviderId, ServedModelLoadState,
            ServedModelStatus,
        };
        let served = |load_state| ServedModelStatus {
            model_id: "model".into(),
            model_alias: None,
            provider: RuntimeProviderId::Torch,
            profile_id: RuntimeProfileId::parse("torch").unwrap(),
            load_state,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        assert_ne!(
            served_settings(&served(ServedModelLoadState::Loading)),
            served_settings(&served(ServedModelLoadState::Loaded))
        );
    }
}
