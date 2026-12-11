//! What the reconcile loop last did, for `GET /system/order-path` (gap #45).
//!
//! Written after every pass, read by the route. One lock over the whole
//! record, never held across an await, so a reader can never pair a new
//! pass time with the previous pass's outcome.

use std::sync::Mutex;

use super::sweep::TickStats;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassRecord {
    /// When the pass finished, unix ns.
    pub at_ns: i64,
    /// The broker order fetch succeeded (`TickStats.reconcile.is_some()`).
    pub fetch_ok: bool,
    /// Protective orders that could not be placed this pass.
    pub protect_failed: u64,
    /// Instruments left partly uncovered by live broker stops (#162).
    pub uncovered_instruments: u64,
    /// The protection sweep could not read its candidates: nothing examined.
    pub protect_read_failed: bool,
    /// Recovered updates that could not be produced to the bus.
    pub produce_errors: u64,
    /// The stale-pending query failed: no pending submission resolved.
    pub pending_read_failed: bool,
    /// Pending rows whose resolution could not be written.
    pub pending_write_errors: u64,
    /// The order fetch filled its page: orders past the cut were not seen.
    pub page_truncated: bool,
    /// Pending rows a full page could not resolve and the per-key read did
    /// not either: still pending, fate unknown.
    pub pending_unconfirmed: u64,
}

#[derive(Debug)]
pub struct ReconcileBeat {
    /// When the loop started, unix ns: "no pass yet" is only alarming once
    /// it has had time to make one.
    pub started_ns: i64,
    last: Mutex<Option<PassRecord>>,
}

impl ReconcileBeat {
    pub fn new(started_ns: i64) -> Self {
        Self {
            started_ns,
            last: Mutex::new(None),
        }
    }

    pub fn record(&self, at_ns: i64, stats: &TickStats) {
        let rec = PassRecord {
            at_ns,
            fetch_ok: stats.reconcile.is_some(),
            protect_failed: stats.protect.failed,
            uncovered_instruments: stats.protect.uncovered_instruments,
            protect_read_failed: stats.protect.read_failed,
            produce_errors: stats.reconcile.as_ref().map_or(0, |r| r.produce_errors),
            pending_read_failed: stats
                .reconcile
                .as_ref()
                .is_some_and(|r| r.pending_read_failed),
            pending_write_errors: stats
                .reconcile
                .as_ref()
                .map_or(0, |r| r.pending_write_errors),
            page_truncated: stats.reconcile.as_ref().is_some_and(|r| r.page_truncated),
            pending_unconfirmed: stats
                .reconcile
                .as_ref()
                .map_or(0, |r| r.pending_unconfirmed),
        };
        // A poisoned lock still holds a usable record: recording must never
        // fail the loop.
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(rec);
    }

    pub fn snapshot(&self) -> Option<PassRecord> {
        *self.last.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile::sweep::SweepStats;

    #[test]
    fn a_fresh_beat_has_no_pass_and_records_the_latest() {
        let b = ReconcileBeat::new(5);
        assert_eq!(b.snapshot(), None);
        let mut stats = TickStats::default();
        b.record(10, &stats);
        assert_eq!(
            b.snapshot(),
            Some(PassRecord {
                at_ns: 10,
                fetch_ok: false,
                protect_failed: 0,
                uncovered_instruments: 0,
                protect_read_failed: false,
                produce_errors: 0,
                pending_read_failed: false,
                pending_write_errors: 0,
                page_truncated: false,
                pending_unconfirmed: 0,
            })
        );
        stats.reconcile = Some(SweepStats {
            produce_errors: 3,
            pending_read_failed: true,
            pending_write_errors: 2,
            page_truncated: true,
            pending_unconfirmed: 1,
            ..Default::default()
        });
        stats.protect.failed = 2;
        stats.protect.uncovered_instruments = 1;
        stats.protect.read_failed = true;
        b.record(20, &stats);
        let s = b.snapshot().unwrap();
        assert_eq!(
            (
                s.at_ns,
                s.fetch_ok,
                s.protect_failed,
                s.uncovered_instruments
            ),
            (20, true, 2, 1)
        );
        assert!(s.protect_read_failed);
        assert_eq!(s.produce_errors, 3);
        assert!(s.pending_read_failed);
        assert_eq!(s.pending_write_errors, 2);
        assert!(s.page_truncated);
        assert_eq!(s.pending_unconfirmed, 1);
    }
}
