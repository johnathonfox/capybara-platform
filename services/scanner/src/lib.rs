//! Pre-market scanner: rank the whole tradable US equity universe by gap and
//! volume between 04:00 and 09:30 ET, and publish the result for the UI.
//!
//! # Why this is its own service
//!
//! CLAUDE.md puts vendor calls in feed handlers or batch jobs. This is a batch
//! job on a loop — the shape `services/agent-runner/src/factory/schedule.rs`
//! already establishes. It deliberately does NOT ride `feed-handlers`: that
//! service's `RateGate` paces the gap-backfill keeping the live tape
//! continuous, and sharing it with a 13k-symbol REST fan-out would risk the
//! market-data spine for a display feature.
//!
//! # What it does not touch
//!
//! Nothing here writes to Kafka or TimescaleDB, and nothing here acquires an
//! `instrument_id`. The scan covers ~13,000 VENDOR symbols; the platform's
//! instrument registry is a handful, and instrument identity comes only from
//! `contracts/registry/instruments.yaml` (CLAUDE.md). Scanner rows are display
//! data — the order path rejects anything not in that registry, which is what
//! keeps this feature unable to place a trade.

pub mod config;
pub mod publish;
pub mod rank;
pub mod universe;
pub mod vendor;

/// Whether a pass should do work.
///
/// Both halves are required and neither implies the other: the clock says
/// pre-market on Christmas morning too, and the calendar says "session" all
/// through the afternoon. `/v2/clock`'s `is_open` cannot substitute for either
/// — it is `false` at 04:00 on an ordinary weekday exactly as it is on a
/// holiday.
pub fn should_scan(now_ns: i64, is_trading_day: bool) -> bool {
    is_trading_day && common::session::is_us_pre_market(now_ns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::America::New_York;

    fn et_ns(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    #[test]
    fn scans_inside_the_pre_market_window_on_a_session_day() {
        // 2026-08-19 is a Wednesday.
        assert!(should_scan(et_ns(2026, 8, 19, 7, 0), true));
    }

    /// The case the market calendar exists for: the clock reads pre-market on
    /// a holiday exactly as it does on a session day.
    #[test]
    fn does_not_scan_on_a_non_session_day_even_inside_the_window() {
        assert!(!should_scan(et_ns(2026, 8, 19, 7, 0), false));
    }

    #[test]
    fn does_not_scan_once_the_regular_session_opens() {
        assert!(!should_scan(et_ns(2026, 8, 19, 9, 30), true));
    }

    #[test]
    fn does_not_scan_after_hours() {
        assert!(!should_scan(et_ns(2026, 8, 19, 17, 0), true));
    }

    #[test]
    fn does_not_scan_overnight_before_the_window_opens() {
        assert!(!should_scan(et_ns(2026, 8, 19, 3, 59), true));
    }
}
