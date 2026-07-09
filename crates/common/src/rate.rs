//! Client-side min-interval pacing for outbound calls. LESSONS: pace outbound
//! broker calls client-side (paper ≈ 200 req/min); relying on the vendor SDK's
//! 429 retry-after is worse than simply waiting for a slot up front.

use std::time::{Duration, Instant};

/// How long to wait before the next call is allowed, given how long it's been
/// since the last one. Pure so the interval math is unit-testable without a
/// clock or a sleep.
pub fn remaining(elapsed: Duration, min_interval: Duration) -> Duration {
    min_interval.saturating_sub(elapsed)
}

/// A cancellation-safe gate that enforces a minimum interval between outbound
/// calls. `wait` sleeps (if needed) then records the call time; callers await
/// it immediately before each paced call.
pub struct RateGate {
    min_interval: Duration,
    last: Option<Instant>,
}

impl RateGate {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last: None,
        }
    }

    /// Sleep until the next call is allowed (no-op on the first call), then
    /// mark this instant as the last call time. Uses `tokio::time::sleep`,
    /// which is cancellation-safe: dropping the future (e.g. on a select!
    /// timeout elsewhere) leaves no side effects, so a cancelled `wait` never
    /// desyncs the gate's notion of "last call".
    pub async fn wait(&mut self) {
        if let Some(last) = self.last {
            let delay = remaining(last.elapsed(), self.min_interval);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        self.last = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_less_than_interval_yields_positive_remaining() {
        let remaining = remaining(Duration::from_millis(100), Duration::from_millis(300));
        assert_eq!(remaining, Duration::from_millis(200));
    }

    #[test]
    fn elapsed_at_interval_yields_zero_remaining() {
        let remaining = remaining(Duration::from_millis(300), Duration::from_millis(300));
        assert_eq!(remaining, Duration::ZERO);
    }

    #[test]
    fn elapsed_past_interval_yields_zero_remaining_not_negative() {
        let remaining = remaining(Duration::from_millis(500), Duration::from_millis(300));
        assert_eq!(remaining, Duration::ZERO);
    }

    #[test]
    fn zero_elapsed_yields_full_interval() {
        let remaining = remaining(Duration::ZERO, Duration::from_millis(300));
        assert_eq!(remaining, Duration::from_millis(300));
    }
}
