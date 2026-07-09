//! Bounded reconnect backoff. Every long-lived vendor socket needs to survive
//! drops without hammering the upstream: start at 1s, double on each consecutive
//! failure up to a 30s cap, and reset to the initial delay only after a *clean*
//! connect — not merely after a connect attempt (LESSONS §2).

use std::time::Duration;

const INITIAL: Duration = Duration::from_secs(1);
const MAX: Duration = Duration::from_secs(30);

/// Exponential-with-cap reconnect delay tracker.
pub struct Backoff {
    current: Duration,
}

impl Backoff {
    pub fn new() -> Self {
        Self { current: INITIAL }
    }

    /// Return the delay to wait before the next attempt, then double it (capped).
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.current;
        self.current = (self.current * 2).min(MAX);
        delay
    }

    /// Reset to the initial delay. Call only after a clean, authenticated,
    /// subscribed connect — so a connect that fails mid-handshake keeps backing
    /// off rather than resetting.
    pub fn reset(&mut self) {
        self.current = INITIAL;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_each_failure_up_to_the_cap() {
        let mut b = Backoff::new();
        assert_eq!(b.next_delay(), Duration::from_secs(1));
        assert_eq!(b.next_delay(), Duration::from_secs(2));
        assert_eq!(b.next_delay(), Duration::from_secs(4));
        assert_eq!(b.next_delay(), Duration::from_secs(8));
        assert_eq!(b.next_delay(), Duration::from_secs(16));
        assert_eq!(b.next_delay(), Duration::from_secs(30)); // capped, not 32
        assert_eq!(b.next_delay(), Duration::from_secs(30)); // stays at cap
    }

    #[test]
    fn reset_returns_to_initial_only_when_called() {
        let mut b = Backoff::new();
        b.next_delay();
        b.next_delay();
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_secs(1));
    }
}
