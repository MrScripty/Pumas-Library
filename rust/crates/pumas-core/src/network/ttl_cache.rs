//! A small in-memory cache whose entries expire.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct Entry<V> {
    value: V,
    stored: Instant,
}

/// Up to `capacity` values by name, each kept for `ttl` after it is stored.
/// Storing a value again restarts its time. A new value in a full cache
/// replaces the one stored longest ago, which would be the next to expire.
pub(super) struct TtlCache<V> {
    entries: Mutex<HashMap<String, Entry<V>>>,
    ttl: Duration,
    capacity: usize,
}

impl<V: Clone> TtlCache<V> {
    pub(super) fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl,
            capacity,
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<V> {
        self.get_at(key, Instant::now())
    }

    pub(super) fn insert(&self, key: &str, value: V) {
        self.insert_at(key, value, Instant::now());
    }

    pub(super) fn invalidate(&self, key: &str) {
        self.entries().remove(key);
    }

    fn get_at(&self, key: &str, now: Instant) -> Option<V> {
        self.entries()
            .get(key)
            .filter(|entry| self.is_live(entry, now))
            .map(|entry| entry.value.clone())
    }

    fn insert_at(&self, key: &str, value: V, now: Instant) {
        let mut entries = self.entries();
        entries.retain(|_, entry| self.is_live(entry, now));
        if !entries.contains_key(key) && entries.len() >= self.capacity {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.stored)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(key.to_string(), Entry { value, stored: now });
    }

    fn is_live(&self, entry: &Entry<V>, now: Instant) -> bool {
        now.saturating_duration_since(entry.stored) < self.ttl
    }

    /// Every update leaves the map whole, so a panic elsewhere while the lock
    /// was held does not make its entries unusable.
    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry<V>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(60);

    #[test]
    fn a_value_expires_its_ttl_after_it_was_last_stored() {
        let cache = TtlCache::new(TTL, 10);
        let start = Instant::now();
        cache.insert_at("a", 1, start);
        let last_moment = start + TTL - Duration::from_nanos(1);
        assert_eq!(cache.get_at("a", last_moment), Some(1));
        assert_eq!(cache.get_at("a", start + TTL), None);

        // Reading does not extend a value's life; storing it again does.
        cache.insert_at("a", 2, last_moment);
        assert_eq!(cache.get_at("a", start + TTL), Some(2));
        assert_eq!(cache.get_at("a", last_moment + TTL), None);
    }

    #[test]
    fn a_full_cache_replaces_the_value_stored_longest_ago() {
        let cache = TtlCache::new(TTL, 2);
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        cache.insert_at("a", 1, at(0));
        cache.insert_at("b", 2, at(1));
        // Storing a held key again needs no room.
        cache.insert_at("a", 3, at(2));
        cache.insert_at("c", 4, at(3));
        assert_eq!(cache.get_at("a", at(3)), Some(3));
        assert_eq!(cache.get_at("b", at(3)), None);
        assert_eq!(cache.get_at("c", at(3)), Some(4));
    }

    #[test]
    fn an_expired_value_makes_room_before_a_live_one_does() {
        let cache = TtlCache::new(TTL, 2);
        let start = Instant::now();
        cache.insert_at("old", 1, start);
        cache.insert_at("live", 2, start + TTL / 2);
        cache.insert_at("new", 3, start + TTL);
        assert_eq!(cache.get_at("live", start + TTL), Some(2));
        assert_eq!(cache.get_at("new", start + TTL), Some(3));
        assert_eq!(cache.entries().len(), 2);
    }

    #[test]
    fn an_invalidated_value_is_gone() {
        let cache = TtlCache::new(TTL, 10);
        cache.insert("a", 1);
        assert_eq!(cache.get("a"), Some(1));
        cache.invalidate("a");
        assert_eq!(cache.get("a"), None);
    }
}
