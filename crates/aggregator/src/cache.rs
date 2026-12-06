//! Small TTL caches for responses that change slowly.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct TtlMap<K, V> {
    ttl: Duration,
    cap: usize,
    inner: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlMap<K, V> {
    pub fn new(ttl: Duration, cap: usize) -> Self {
        Self { ttl, cap, inner: Mutex::new(HashMap::new()) }
    }

    pub fn get(&self, k: &K) -> Option<V> {
        let m = self.inner.lock().expect("cache lock");
        m.get(k).filter(|(at, _)| at.elapsed() < self.ttl).map(|(_, v)| v.clone())
    }

    pub fn put(&self, k: K, v: V) {
        let mut m = self.inner.lock().expect("cache lock");
        if m.len() >= self.cap {
            let ttl = self.ttl;
            m.retain(|_, (at, _)| at.elapsed() < ttl);
            if m.len() >= self.cap {
                m.clear();
            }
        }
        m.insert(k, (Instant::now(), v));
    }

    pub fn clear(&self) {
        self.inner.lock().expect("cache lock").clear();
    }
}

/// A per-key sliding-window limiter, adequate for low-rate UI actions.
pub struct RateLimiter {
    limit: usize,
    window: Duration,
    hits: Mutex<HashMap<String, Vec<Instant>>>,
}

impl RateLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self { limit, window, hits: Mutex::new(HashMap::new()) }
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut hits = self.hits.lock().expect("limiter lock");
        let window = self.window;
        let recent = hits.entry(key.to_string()).or_default();
        recent.retain(|t| now.duration_since(*t) < window);
        if recent.len() >= self.limit {
            return false;
        }
        recent.push(now);
        if hits.len() > 4096 {
            hits.retain(|_, v| v.last().is_some_and(|t| now.duration_since(*t) < window));
        }
        true
    }
}
