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
//! Probes of one session and question are coalesced: callers that arrive
//! while a probe is in flight take its outcome, and no new probe starts within
//! one budget of the last one, answered or not, so a busy runtime costs at
//! most one caller one budget per window rather than every request one.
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

type Slot<T> = Arc<tokio::sync::Mutex<Record<T>>>;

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
        // Held across the probe on purpose: it serializes only probes of this
        // session and question, each bounded by `budget`, so concurrent
        // callers share one answer instead of each asking a busy runtime.
        let mut record = slot.lock().await;
        if let Some(probed) = record.probed {
            if probed >= arrived {
                // A probe ended while this caller waited: take its outcome.
                return record.outcome(Provenance::Answered);
            }
            if probed.elapsed() < again {
                return record.outcome(Provenance::Recent);
            }
        }
        let budget = if record.answer.is_some() {
            again
        } else {
            first
        };
        let answer = tokio::time::timeout(budget, probe).await.ok().flatten();
        let now = Instant::now();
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
        // A profile's earlier sessions can never be asked again.
        slots.retain(|other, _| {
            other.profile != key.profile
                || (other.generation == key.generation && other.pid == key.pid)
        });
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
}
