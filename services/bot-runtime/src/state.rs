//! The one piece of live-driver state the broker can't give directly:
//! `peak_equity`, a running max of every observed `equity` reading since the
//! process started (seeded from the first read). Peak only ever rises
//! (max-drawdown is peak-to-trough) — `day_start_equity` comes straight from
//! the broker's `last_equity` each bar and needs no local tracking.

use rust_decimal::Decimal;

#[derive(Debug, Default)]
pub struct PeakTracker {
    peak: Option<Decimal>,
}

impl PeakTracker {
    pub fn new() -> Self {
        Self { peak: None }
    }

    /// Resume from a peak recorded by an earlier process (#86). Never lowers a
    /// peak already observed.
    pub fn seed(&mut self, peak: Decimal) {
        self.peak = Some(self.peak.map_or(peak, |p| p.max(peak)));
    }

    /// Observe a new equity reading; returns the running peak.
    pub fn observe(&mut self, equity: Decimal) -> Decimal {
        let new_peak = match self.peak {
            Some(p) => p.max(equity),
            None => equity,
        };
        self.peak = Some(new_peak);
        new_peak
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_observation_seeds_the_peak() {
        let mut t = PeakTracker::new();
        assert_eq!(t.observe(Decimal::from(100_000)), Decimal::from(100_000));
    }

    #[test]
    fn a_lower_reading_does_not_lower_the_peak() {
        let mut t = PeakTracker::new();
        t.observe(Decimal::from(100_000));
        assert_eq!(t.observe(Decimal::from(90_000)), Decimal::from(100_000));
    }

    #[test]
    fn a_higher_reading_raises_the_peak() {
        let mut t = PeakTracker::new();
        t.observe(Decimal::from(100_000));
        t.observe(Decimal::from(90_000));
        assert_eq!(t.observe(Decimal::from(150_000)), Decimal::from(150_000));
    }
}
