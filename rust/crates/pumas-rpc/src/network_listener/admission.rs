//! Who may be connected, and how much of Pumas the network may use at once.
//!
//! A connection counts as a stranger's until a request on it shows a key that
//! is right; strangers share a small bound, of which one source has a part.
//! What key holders run is bounded below what the owner can run, with a part
//! for each key, so neither the owner nor another key is locked out.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify, OwnedSemaphorePermit, Semaphore};

/// Connections that have not shown a right key: in total, and of one source.
/// A client that opens many at once, each with a right key, needs a place for
/// each only until its first request is read.
pub(super) const STRANGERS: usize = 96;
pub(super) const STRANGERS_PER_SOURCE: usize = 24;
/// With those that were told to close and have not yet.
pub(super) const STRANGERS_OPEN: usize = STRANGERS + STRANGERS / 2;
/// Connections of key holders: in total, and of one key.
pub(super) const KEY_HOLDERS: usize = 128;
pub(super) const KEY_HOLDERS_PER_KEY: usize = KEY_HOLDERS / 2;

/// Requests of the network in flight at once: half of the generations Pumas
/// runs, so the owner always has the other half.
pub(super) const IN_FLIGHT: usize = crate::handlers::ACTIVE_GENERATIONS / 2;
/// One key's part of them.
pub(super) const IN_FLIGHT_PER_KEY: usize = IN_FLIGHT / 2;

/// Request bodies held in memory at once: four of the largest, and two of
/// one key.
const BODY_BYTES: usize = 4 * crate::server::MAX_REQUEST_BODY_BYTES;
const BODY_BYTES_PER_KEY: usize = BODY_BYTES / 2;

/// The answer to a source's first wrong key waits this long, and to each
/// further one twice as long, up to the maximum.
const FIRST_DELAY: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_secs(8);
/// After this long without a wrong key, a source starts again.
const FORGIVEN_AFTER: Duration = Duration::from_secs(10 * 60);
/// Answers of one source being delayed at once. Beyond that its connection is
/// closed without an answer, so wrong keys cannot take its every place.
const DELAYED_PER_SOURCE: u32 = 8;
/// Sources whose wrong keys are remembered.
const REMEMBERED_SOURCES: usize = 4096;

/// How long a runtime's reported capacity is used before it is asked again.
const CAPACITY_KNOWN_FOR: Duration = Duration::from_secs(15);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a connection comes from: an IPv4 address, or the `/64` that one IPv6
/// site is given. Taken from the connection, never from a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Source(IpAddr);

impl From<IpAddr> for Source {
    fn from(address: IpAddr) -> Self {
        Self(match address.to_canonical() {
            IpAddr::V6(address) => {
                let network = u128::from(address) & (u128::MAX << 64);
                IpAddr::V6(network.into())
            }
            address => address,
        })
    }
}

/// The key a connection showed: its id, and which value of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShownKey {
    pub(super) id: String,
    pub(super) version: String,
}

struct Connected {
    source: Source,
    key: Option<ShownKey>,
    ended: watch::Sender<bool>,
}

#[derive(Default)]
struct WrongKeys {
    count: u32,
    last: Option<Instant>,
    delayed: u32,
}

#[derive(Default)]
struct Connections {
    open: HashMap<u64, Connected>,
    /// The listener is closed: no more are let in.
    closed: bool,
}

/// The listener's bounds and its open connections.
pub(super) struct Admission {
    /// Held while a large body is parsed, which takes many times its size.
    pub(super) parsing: tokio::sync::Mutex<()>,
    connections: Mutex<Connections>,
    next_id: AtomicU64,
    wrong_keys: Mutex<HashMap<Source, WrongKeys>>,
    in_flight: Arc<Semaphore>,
    in_flight_by_key: Arc<Mutex<HashMap<String, usize>>>,
    bodies: Arc<Mutex<Bodies>>,
    turns: Mutex<HashMap<String, Arc<Turns>>>,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            connections: Mutex::default(),
            next_id: AtomicU64::new(0),
            wrong_keys: Mutex::default(),
            in_flight: Arc::new(Semaphore::new(IN_FLIGHT)),
            in_flight_by_key: Arc::default(),
            bodies: Arc::default(),
            parsing: tokio::sync::Mutex::default(),
            turns: Mutex::default(),
        }
    }
}

/// A connection's place, given up when the connection is dropped.
pub(super) struct Place {
    control: ConnectionControl,
}

impl Place {
    pub(super) fn control(&self) -> &ConnectionControl {
        &self.control
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.control.admission.connections)
            .open
            .remove(&self.control.id);
    }
}

/// One connection, as its requests see it. Only the listener puts it in a
/// request.
#[derive(Clone)]
pub(super) struct ConnectionControl {
    id: u64,
    source: Source,
    ended: watch::Sender<bool>,
    admission: Arc<Admission>,
}

impl ConnectionControl {
    pub(super) fn source(&self) -> Source {
        self.source
    }

    /// Resolves once the connection is to be closed.
    pub(super) fn ended(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut ended = self.ended.subscribe();
        async move {
            if ended.wait_for(|ended| *ended).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Whether no request of it has shown a right key.
    pub(super) fn is_strange(&self) -> bool {
        lock(&self.admission.connections)
            .open
            .get(&self.id)
            .is_some_and(|connected| connected.key.is_none())
    }

    pub(super) fn end(&self) {
        self.ended.send_replace(true);
    }

    /// The connection showed a right key. Refused when too many connections
    /// already use it.
    pub(super) fn show(&self, key: ShownKey) -> Result<(), usize> {
        let connections = &mut lock(&self.admission.connections).open;
        let holding = |id: Option<&str>| {
            connections
                .iter()
                .filter(|(other, connected)| {
                    **other != self.id
                        && connected
                            .key
                            .as_ref()
                            .is_some_and(|shown| id.is_none_or(|id| shown.id == id))
                })
                .count()
        };
        if holding(Some(&key.id)) >= KEY_HOLDERS_PER_KEY {
            return Err(KEY_HOLDERS_PER_KEY);
        }
        if holding(None) >= KEY_HOLDERS {
            return Err(KEY_HOLDERS);
        }
        if let Some(connected) = connections.get_mut(&self.id) {
            connected.key = Some(key);
        }
        Ok(())
    }
}

impl Admission {
    /// A place for a new connection, unless its source has its part. When
    /// strangers have every place, the source with the most gives one up, so a
    /// few sources cannot keep the others out.
    pub(super) fn connect(self: &Arc<Self>, peer: IpAddr) -> Option<Place> {
        let source = Source::from(peer);
        let mut connections = lock(&self.connections);
        if connections.closed {
            return None;
        }
        let connections = &mut connections.open;
        let mut by_source: HashMap<Source, usize> = HashMap::new();
        let mut closing = 0;
        for other in connections.values().filter(|other| other.key.is_none()) {
            if *other.ended.borrow() {
                closing += 1;
            } else {
                *by_source.entry(other.source).or_default() += 1;
            }
        }
        let total: usize = by_source.values().sum();
        let own = by_source.get(&source).copied().unwrap_or_default();
        if own >= STRANGERS_PER_SOURCE || total + closing >= STRANGERS_OPEN {
            return None;
        }
        if total >= STRANGERS {
            let (most, count) = by_source.iter().max_by_key(|(_, count)| **count)?;
            if *count <= own + 1 {
                return None;
            }
            let (_, oldest) = connections
                .iter()
                .filter(|(_, other)| {
                    other.source == *most && other.key.is_none() && !*other.ended.borrow()
                })
                .min_by_key(|(id, _)| **id)?;
            oldest.ended.send_replace(true);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let ended = watch::Sender::new(false);
        connections.insert(
            id,
            Connected {
                source,
                key: None,
                ended: ended.clone(),
            },
        );
        Some(Place {
            control: ConnectionControl {
                id,
                source,
                ended,
                admission: self.clone(),
            },
        })
    }

    /// Close every connection, and let no more in.
    pub(super) fn end_all(&self) {
        let mut connections = lock(&self.connections);
        connections.closed = true;
        for connected in connections.open.values() {
            connected.ended.send_replace(true);
        }
    }

    /// Close the connections whose key is not `current` any more: revoked, or
    /// given a new value.
    pub(super) fn end_outdated(&self, current: impl Fn(&ShownKey) -> bool) {
        for connected in lock(&self.connections).open.values() {
            if connected.key.as_ref().is_some_and(|key| !current(key)) {
                connected.ended.send_replace(true);
            }
        }
    }

    /// Wait before the answer to a wrong key from `source`. `false` when too
    /// many of its answers wait already.
    pub(super) async fn delay_wrong_key(&self, source: Source) -> bool {
        let Some(delay) = self.wrong_key(source, Instant::now()) else {
            return false;
        };
        let _waiting = Delayed { of: self, source };
        tokio::time::sleep(delay).await;
        true
    }

    /// How long the answer to this wrong key waits. Each wait returned is
    /// counted until its [`Delayed`] is dropped.
    fn wrong_key(&self, source: Source, now: Instant) -> Option<Duration> {
        let mut sources = lock(&self.wrong_keys);
        if !sources.contains_key(&source) && sources.len() >= REMEMBERED_SOURCES {
            forget_some(&mut sources, now);
        }
        let known = sources.entry(source).or_default();
        if known.last.is_some_and(|last| now - last > FORGIVEN_AFTER) {
            known.count = 0;
        }
        known.count = known.count.saturating_add(1);
        known.last = Some(now);
        if known.count.is_power_of_two() {
            tracing::warn!(from = %source.0, count = known.count, "A caller on the network sent a wrong endpoint key");
        }
        if known.delayed >= DELAYED_PER_SOURCE {
            return None;
        }
        known.delayed += 1;
        let doublings = (known.count - 1).min(16);
        Some((FIRST_DELAY * 2u32.pow(doublings)).min(MAX_DELAY))
    }

    /// A place for one request of `key`, held until its answer is delivered.
    pub(super) fn begin(&self, key: &str) -> Result<InFlight, usize> {
        let total = self
            .in_flight
            .clone()
            .try_acquire_owned()
            .map_err(|_| IN_FLIGHT)?;
        let mut by_key = lock(&self.in_flight_by_key);
        let own = by_key.entry(key.to_owned()).or_default();
        if *own >= IN_FLIGHT_PER_KEY {
            return Err(IN_FLIGHT_PER_KEY);
        }
        *own += 1;
        Ok(InFlight {
            key: key.to_owned(),
            by_key: self.in_flight_by_key.clone(),
            _total: total,
        })
    }

    /// Memory for a body of `key`, which grows as the body arrives.
    pub(super) fn body(&self, key: &str) -> BodyMemory {
        BodyMemory {
            bodies: self.bodies.clone(),
            key: key.to_owned(),
            bytes: 0,
        }
    }

    /// The turns of one served model.
    pub(super) fn turns(&self, model: &str) -> Arc<Turns> {
        let mut turns = lock(&self.turns);
        // Models that nobody waits for or runs are forgotten.
        turns.retain(|name, turns| name == model || Arc::strong_count(turns) > 1);
        turns.entry(model.to_owned()).or_default().clone()
    }
}

/// Make room: sources that are forgiven, else the one that has been quiet
/// longest.
fn forget_some(sources: &mut HashMap<Source, WrongKeys>, now: Instant) {
    let idle = |known: &WrongKeys| known.delayed == 0;
    sources.retain(|_, known| {
        !idle(known) || known.last.is_some_and(|last| now - last <= FORGIVEN_AFTER)
    });
    if sources.len() >= REMEMBERED_SOURCES {
        let quietest = sources
            .iter()
            .filter(|(_, known)| idle(known))
            .min_by_key(|(_, known)| known.last)
            .map(|(source, _)| *source);
        if let Some(quietest) = quietest {
            sources.remove(&quietest);
        }
    }
}

#[derive(Default)]
struct Bodies {
    bytes: usize,
    by_key: HashMap<String, usize>,
}

/// What one request's body takes of the memory for bodies. Only bytes that
/// arrived count, so a slow or unfinished body takes nothing from others.
pub(super) struct BodyMemory {
    bodies: Arc<Mutex<Bodies>>,
    key: String,
    bytes: usize,
}

impl BodyMemory {
    /// Room for `bytes` more; `false` while others, or this key, hold it.
    pub(super) fn grow(&mut self, bytes: usize) -> bool {
        let mut bodies = lock(&self.bodies);
        let own = bodies.by_key.get(&self.key).copied().unwrap_or_default();
        if bodies.bytes + bytes > BODY_BYTES || own + bytes > BODY_BYTES_PER_KEY {
            return false;
        }
        bodies.bytes += bytes;
        bodies.by_key.insert(self.key.clone(), own + bytes);
        self.bytes += bytes;
        true
    }
}

impl Drop for BodyMemory {
    fn drop(&mut self) {
        let mut bodies = lock(&self.bodies);
        bodies.bytes -= self.bytes;
        if let Some(own) = bodies.by_key.get_mut(&self.key) {
            *own -= self.bytes;
            if *own == 0 {
                bodies.by_key.remove(&self.key);
            }
        }
    }
}

struct Delayed<'a> {
    of: &'a Admission,
    source: Source,
}

impl Drop for Delayed<'_> {
    fn drop(&mut self) {
        if let Some(known) = lock(&self.of.wrong_keys).get_mut(&self.source) {
            known.delayed = known.delayed.saturating_sub(1);
        }
    }
}

/// One request's place among those in flight.
pub(super) struct InFlight {
    key: String,
    by_key: Arc<Mutex<HashMap<String, usize>>>,
    _total: OwnedSemaphorePermit,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut by_key = lock(&self.by_key);
        if let Some(own) = by_key.get_mut(&self.key) {
            *own -= 1;
            if *own == 0 {
                by_key.remove(&self.key);
            }
        }
    }
}

/// How many of a served model's requests at once come from the network.
#[derive(Default)]
pub(super) struct Turns {
    state: Mutex<TurnState>,
    freed: Notify,
}

#[derive(Default)]
struct TurnState {
    running: usize,
    /// How many may run, and when the runtime said so.
    limit: Option<(usize, Instant)>,
    texts_apart: bool,
    /// Who waits for a turn, first come first served.
    line: VecDeque<u64>,
    next_ticket: u64,
}

impl TurnState {
    fn has_room(&self) -> bool {
        self.running < self.limit.map_or(1, |(limit, _)| limit)
    }
}

/// A place in the line for a turn, given up when its request leaves.
struct InLine<'a> {
    turns: &'a Turns,
    ticket: u64,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.turns.state);
        state.line.retain(|ticket| *ticket != self.ticket);
        drop(state);
        // There may be room for the next one too.
        self.turns.freed.notify_waiters();
    }
}

/// The network's share of a runtime that takes `slots` requests at once: all
/// but one, which stays the owner's. A runtime with one slot, or that does
/// not say, gets one request of the network at a time.
fn share(slots: Option<u32>) -> usize {
    slots.map_or(1, |slots| slots.saturating_sub(1).max(1) as usize)
}

impl Turns {
    /// Whether the runtime's capacity must be read before a turn is given.
    pub(super) fn capacity_is_old(&self) -> bool {
        lock(&self.state)
            .limit
            .is_none_or(|(_, read)| read.elapsed() > CAPACITY_KNOWN_FOR)
    }

    /// Whether the runtime runs each text of a list as a request of its own.
    pub(super) fn takes_texts_apart(&self) -> bool {
        lock(&self.state).texts_apart
    }

    pub(super) fn set_capacity(&self, slots: Option<u32>, texts_apart: bool) {
        let mut state = lock(&self.state);
        state.limit = Some((share(slots), Instant::now()));
        state.texts_apart = texts_apart;
        drop(state);
        self.freed.notify_waiters();
    }

    /// A turn, if one is free and nobody waits for it.
    pub(super) fn try_take(self: &Arc<Self>) -> Option<Turn> {
        let mut state = lock(&self.state);
        (state.line.is_empty() && state.has_room()).then(|| {
            state.running += 1;
            Turn(self.clone())
        })
    }

    /// Wait in line for a turn.
    pub(super) async fn take(self: &Arc<Self>) -> Turn {
        let place = {
            let mut state = lock(&self.state);
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.line.push_back(ticket);
            InLine {
                turns: self,
                ticket,
            }
        };
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            // Listening before looking, so no freed turn is missed.
            freed.as_mut().enable();
            {
                let mut state = lock(&self.state);
                if state.line.front() == Some(&place.ticket) && state.has_room() {
                    state.running += 1;
                    return Turn(self.clone());
                }
            }
            freed.await;
        }
    }
}

/// One turn, held until the answer is delivered.
pub(super) struct Turn(Arc<Turns>);

impl Drop for Turn {
    fn drop(&mut self) {
        lock(&self.0.state).running -= 1;
        self.0.freed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(last: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, last])
    }

    fn key(id: &str) -> ShownKey {
        ShownKey {
            id: id.into(),
            version: "1".into(),
        }
    }

    #[test]
    fn one_source_cannot_take_every_strangers_place() {
        let admission = Arc::new(Admission::default());
        let held: Vec<_> = (0..STRANGERS_PER_SOURCE)
            .map(|_| admission.connect(peer(1)).unwrap())
            .collect();
        assert!(admission.connect(peer(1)).is_none());
        // The same address written as IPv6 is the same source.
        assert!(admission
            .connect("::ffff:10.0.0.1".parse().unwrap())
            .is_none());
        let other = admission.connect(peer(2)).unwrap();
        // One that shows a right key is a stranger no more.
        held[0].control().show(key("a")).unwrap();
        let again = admission.connect(peer(1)).unwrap();
        drop((held, other, again));
        assert!(lock(&admission.connections).open.is_empty());
        let site = |host: u8| format!("fd00:1:2:3::{host}").parse::<IpAddr>().unwrap();
        assert_eq!(Source::from(site(1)), Source::from(site(2)));
    }

    #[test]
    fn a_few_sources_cannot_keep_the_others_out() {
        let admission = Arc::new(Admission::default());
        let mut held: Vec<_> = (0..STRANGERS)
            .map(|n| admission.connect(peer((n / STRANGERS_PER_SOURCE) as u8)))
            .map(Option::unwrap)
            .collect();
        let ended = |held: &[Place]| -> Vec<usize> {
            let ended = |place: &Place| *place.control().ended.borrow();
            (0..held.len()).filter(|n| ended(&held[*n])).collect()
        };
        for new in 1..=3 {
            held.push(admission.connect(peer(100 + new)).unwrap());
        }
        // The oldest of those that had the most, and no newcomer.
        let gone = ended(&held);
        assert_eq!(gone.len(), 3);
        assert!(
            gone.iter().all(|n| n % STRANGERS_PER_SOURCE == 0),
            "{gone:?}"
        );
        // What was told to close and does not is bounded too.
        let more = (0..200)
            .map_while(|n| admission.connect(peer(110 + n % 100)))
            .collect::<Vec<_>>();
        assert!(held.len() + more.len() <= STRANGERS_OPEN);
    }

    #[test]
    fn body_memory_counts_what_arrived_and_leaves_other_keys_their_part() {
        let admission = Admission::default();
        let mut idle: Vec<_> = (0..64).map(|_| admission.body("a")).collect();
        assert!(idle[0].grow(BODY_BYTES_PER_KEY));
        assert!(!idle[1].grow(1));
        let mut other = admission.body("b");
        assert!(other.grow(BODY_BYTES_PER_KEY));
        assert!(!admission.body("c").grow(1));
        drop((idle, other));
        assert_eq!(lock(&admission.bodies).bytes, 0);
        assert!(lock(&admission.bodies).by_key.is_empty());
    }

    #[test]
    fn strangers_and_key_holders_are_bounded_apart() {
        let admission = Arc::new(Admission::default());
        let mut held = Vec::new();
        for id in ["a", "b"] {
            for _ in 0..KEY_HOLDERS_PER_KEY {
                let place = admission.connect(peer(1)).unwrap();
                place.control().show(key(id)).unwrap();
                held.push(place);
            }
        }
        let more = admission.connect(peer(1)).unwrap();
        assert_eq!(more.control().show(key("a")), Err(KEY_HOLDERS_PER_KEY));
        assert_eq!(more.control().show(key("c")), Err(KEY_HOLDERS));
        // A connection in use keeps its place, and may show its key again.
        held[0].control().show(key("a")).unwrap();
        drop(more);
        let strangers: Vec<_> = (0..STRANGERS)
            .map(|n| admission.connect(peer((n / STRANGERS_PER_SOURCE) as u8)))
            .collect();
        assert!(strangers.iter().all(Option::is_some));
        assert!(admission.connect(peer(0)).is_none());
    }

    #[tokio::test]
    async fn only_connections_of_an_outdated_key_are_ended() {
        let admission = Arc::new(Admission::default());
        let places: Vec<_> = (0..3)
            .map(|_| admission.connect(peer(1)).unwrap())
            .collect();
        places[0].control().show(key("a")).unwrap();
        places[1].control().show(key("b")).unwrap();
        admission.end_outdated(|shown| shown.id == "b");
        places[0].control().ended().await;
        for place in &places[1..] {
            assert!(!*place.control().ended.borrow());
        }
        admission.end_all();
        places[1].control().ended().await;
        places[2].control().ended().await;
    }

    #[test]
    fn wrong_keys_wait_longer_each_time_for_their_source_only() {
        let admission = Admission::default();
        let now = Instant::now();
        let source = Source::from(peer(1));
        let wait = |source, now| {
            let delay = admission.wrong_key(source, now);
            lock(&admission.wrong_keys)
                .get_mut(&source)
                .unwrap()
                .delayed = 0;
            delay.unwrap()
        };
        let waits: Vec<_> = (0..7).map(|_| wait(source, now)).collect();
        assert_eq!(waits[0], FIRST_DELAY);
        assert_eq!(waits[1], FIRST_DELAY * 2);
        assert_eq!(waits[6], MAX_DELAY);
        assert_eq!(wait(Source::from(peer(2)), now), FIRST_DELAY);
        let later = now + FORGIVEN_AFTER + Duration::from_secs(1);
        assert_eq!(wait(source, later), FIRST_DELAY);
        for _ in 0..DELAYED_PER_SOURCE {
            assert!(admission.wrong_key(source, later).is_some());
        }
        assert!(admission.wrong_key(source, later).is_none());
    }

    #[test]
    fn the_sources_remembered_are_bounded() {
        let admission = Admission::default();
        let now = Instant::now();
        for n in 0..REMEMBERED_SOURCES as u32 + 100 {
            let source = Source::from(IpAddr::V4(n.into()));
            admission.wrong_key(source, now);
            lock(&admission.wrong_keys)
                .get_mut(&source)
                .unwrap()
                .delayed = 0;
        }
        assert!(lock(&admission.wrong_keys).len() <= REMEMBERED_SOURCES);
    }

    #[test]
    fn one_key_leaves_places_for_another() {
        let admission = Admission::default();
        let held: Vec<_> = (0..IN_FLIGHT_PER_KEY)
            .map(|_| admission.begin("a").unwrap())
            .collect();
        assert_eq!(admission.begin("a").err(), Some(IN_FLIGHT_PER_KEY));
        let other: Vec<_> = (0..IN_FLIGHT_PER_KEY)
            .map(|_| admission.begin("b").unwrap())
            .collect();
        assert_eq!(admission.begin("c").err(), Some(IN_FLIGHT));
        drop((held, other));
        assert!(admission.begin("a").is_ok());
        assert_eq!(admission.in_flight.available_permits(), IN_FLIGHT);
    }

    #[tokio::test]
    async fn the_network_leaves_the_owner_a_slot_where_there_are_two() {
        assert_eq!(
            [None, Some(0), Some(1), Some(2), Some(4)].map(share),
            [1, 1, 1, 1, 3]
        );
        let admission = Admission::default();
        let turns = admission.turns("writer");
        assert!(turns.capacity_is_old());
        turns.set_capacity(Some(3), true);
        assert!(!turns.capacity_is_old());
        let first = turns.take().await;
        let _second = turns.take().await;
        let waiting = tokio::spawn({
            let turns = turns.clone();
            async move { drop(turns.take().await) }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        // Another model's turns are its own.
        drop(admission.turns("other").take().await);
        assert!(!waiting.is_finished());
        drop(first);
        waiting.await.unwrap();
    }

    #[tokio::test]
    async fn turns_are_given_in_the_order_they_were_asked_for() {
        let turns = Arc::new(Turns::default());
        let first = turns.take().await;
        let mut gone = Box::pin(turns.take());
        let mut second = Box::pin(turns.take());
        assert!(futures::poll!(&mut gone).is_pending());
        assert!(futures::poll!(&mut second).is_pending());
        drop(first);
        // One who gave a turn back does not go before those who wait.
        assert!(turns.try_take().is_none());
        let mut again = Box::pin(turns.take());
        assert!(futures::poll!(&mut again).is_pending());
        // One that leaves gives its place to the next.
        drop(gone);
        let second = second.await;
        assert!(futures::poll!(&mut again).is_pending());
        drop(second);
        drop(again.await);
        assert!(turns.try_take().is_some());
        assert!(lock(&turns.state).line.is_empty());
    }
}
