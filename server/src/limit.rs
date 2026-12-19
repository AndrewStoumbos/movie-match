//! Limits on how often something may be done.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Entries kept before finished windows are cleared out.
const CLEAR_OUT_AT: usize = 10_000;

/// Allows each key `most` goes per `window`, counted from its first.
pub struct Limiter<K> {
    most: u32,
    window: Duration,
    used: Mutex<HashMap<K, (Instant, u32)>>,
}

impl<K: Eq + Hash> Limiter<K> {
    pub fn new(most: u32, window: Duration) -> Self {
        Self {
            most,
            window,
            used: Mutex::new(HashMap::new()),
        }
    }

    /// Uses one of `key`'s goes. `false` if none are left.
    pub fn allow(&self, key: K) -> bool {
        let now = Instant::now();
        let mut used = self.used();
        if used.len() >= CLEAR_OUT_AT {
            used.retain(|_, (since, _)| now.duration_since(*since) < self.window);
        }
        let (since, count) = used.entry(key).or_insert((now, 0));
        if now.duration_since(*since) >= self.window {
            (*since, *count) = (now, 0);
        }
        if *count >= self.most {
            return false;
        }
        *count += 1;
        true
    }

    /// Gives back a go that turned out not to count.
    pub fn give_back(&self, key: &K) {
        if let Some((_, count)) = self.used().get_mut(key) {
            *count = count.saturating_sub(1);
        }
    }

    fn used(&self) -> MutexGuard<'_, HashMap<K, (Instant, u32)>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
