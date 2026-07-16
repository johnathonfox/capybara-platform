//! In-process fixed-window rate limiter (the spec's "token bucket": N attempts
//! per window). Pure and clock-injected (`now_ns`) so tests are deterministic
//! with zero sleeps. Keyed by username at the call site.

use std::collections::HashMap;

/// Hard cap on distinct live keys. Bounds memory even against an intra-window
/// flood of unique attacker-supplied usernames; ~100k entries is a few MB and
/// far above any real user count. A new key beyond the cap fails closed.
const MAX_TRACKED_KEYS: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Limited,
}

struct Bucket {
    count: u32,
    window_start_ns: i64,
}

pub struct RateLimiter {
    max: u32,
    window_ns: i64,
    max_keys: usize,
    buckets: HashMap<String, Bucket>,
}

impl RateLimiter {
    pub fn new(max: u32, window_ns: i64) -> Self {
        Self::with_max_keys(max, window_ns, MAX_TRACKED_KEYS)
    }

    pub(crate) fn with_max_keys(max: u32, window_ns: i64, max_keys: usize) -> Self {
        Self {
            max,
            window_ns,
            max_keys,
            buckets: HashMap::new(),
        }
    }

    /// Record an attempt for `key` at `now_ns`. `Limited` once `max` attempts
    /// land inside a `window_ns` window; the window resets on the first attempt
    /// after it elapses.
    pub fn check(&mut self, key: &str, now_ns: i64) -> Decision {
        // The key is an attacker-supplied username on an unauthenticated
        // endpoint, so the map must not grow without bound. A bucket whose
        // window has fully elapsed carries no state (it would reset on next
        // use), so before admitting a *new* key we drop every elapsed bucket.
        // This bounds the map to keys seen within the last `window_ns`.
        if !self.buckets.contains_key(key) {
            let window_ns = self.window_ns;
            self.buckets
                .retain(|_, b| now_ns - b.window_start_ns < window_ns);
            // Fail closed if a new key would exceed the hard cap: never allocate
            // unboundedly even within a single window.
            if self.buckets.len() >= self.max_keys {
                return Decision::Limited;
            }
        }
        let b = self.buckets.entry(key.to_string()).or_insert(Bucket {
            count: 0,
            window_start_ns: now_ns,
        });
        if now_ns - b.window_start_ns >= self.window_ns {
            b.count = 0;
            b.window_start_ns = now_ns;
        }
        if b.count >= self.max {
            return Decision::Limited;
        }
        b.count += 1;
        Decision::Allowed
    }

    /// Number of live buckets — the map's memory footprint. Bounded to keys
    /// seen within the last `window_ns` by the prune in `check`.
    pub fn tracked_keys(&self) -> usize {
        self.buckets.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: i64 = 60_000_000_000;

    #[test]
    fn allows_up_to_max_then_limits() {
        let mut rl = RateLimiter::new(3, WIN);
        assert_eq!(rl.check("u", 0), Decision::Allowed);
        assert_eq!(rl.check("u", 0), Decision::Allowed);
        assert_eq!(rl.check("u", 0), Decision::Allowed);
        assert_eq!(rl.check("u", 0), Decision::Limited);
    }
    #[test]
    fn window_resets_after_elapse() {
        let mut rl = RateLimiter::new(1, WIN);
        assert_eq!(rl.check("u", 0), Decision::Allowed);
        assert_eq!(rl.check("u", 10), Decision::Limited);
        assert_eq!(rl.check("u", WIN), Decision::Allowed);
    }
    #[test]
    fn keys_are_independent() {
        let mut rl = RateLimiter::new(1, WIN);
        assert_eq!(rl.check("a", 0), Decision::Allowed);
        assert_eq!(rl.check("b", 0), Decision::Allowed);
        assert_eq!(rl.check("a", 0), Decision::Limited);
    }

    #[test]
    fn elapsed_keys_are_pruned_so_the_map_stays_bounded() {
        let mut rl = RateLimiter::new(1, WIN);
        // A flood of distinct attacker-supplied keys inside one window.
        for i in 0..1000 {
            rl.check(&format!("attacker-{i}"), 0);
        }
        assert_eq!(rl.tracked_keys(), 1000);
        // Once the window elapses, admitting one new key drops all the stale
        // ones — the map does not grow without bound.
        assert_eq!(rl.check("fresh", WIN + 1), Decision::Allowed);
        assert_eq!(rl.tracked_keys(), 1);
    }

    #[test]
    fn new_keys_beyond_the_hard_cap_fail_closed() {
        // Cap of 2 live keys, all within one window.
        let mut rl = RateLimiter::with_max_keys(5, WIN, 2);
        assert_eq!(rl.check("a", 0), Decision::Allowed);
        assert_eq!(rl.check("b", 0), Decision::Allowed);
        // Third distinct key exceeds the cap → fail closed, and is not stored.
        assert_eq!(rl.check("c", 0), Decision::Limited);
        assert_eq!(rl.tracked_keys(), 2);
        // An already-tracked key is unaffected by the cap.
        assert_eq!(rl.check("a", 0), Decision::Allowed);
        // After the window elapses the stale keys are pruned, freeing room.
        assert_eq!(rl.check("c", WIN + 1), Decision::Allowed);
        assert_eq!(rl.tracked_keys(), 1);
    }
}
