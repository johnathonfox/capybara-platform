//! In-process fixed-window rate limiter (the spec's "token bucket": N attempts
//! per window). Pure and clock-injected (`now_ns`) so tests are deterministic
//! with zero sleeps. Keyed by username at the call site.

use std::collections::HashMap;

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
    buckets: HashMap<String, Bucket>,
}

impl RateLimiter {
    pub fn new(max: u32, window_ns: i64) -> Self {
        Self {
            max,
            window_ns,
            buckets: HashMap::new(),
        }
    }

    /// Record an attempt for `key` at `now_ns`. `Limited` once `max` attempts
    /// land inside a `window_ns` window; the window resets on the first attempt
    /// after it elapses.
    pub fn check(&mut self, key: &str, now_ns: i64) -> Decision {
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
}
