//! US equity trading sessions.
//!
//! One definition of "regular hours", shared by everything that needs it,
//! because the alternative is two: a SQL predicate for backtests and a Rust
//! one for the live path, drifting apart silently. Backtests and live trading
//! disagreeing about when a strategy may act is precisely the class of bug
//! that makes a backtest unfalsifiable.
//!
//! # Why this exists at all
//!
//! Alpaca's equity bars span pre-market (from 04:00 ET) through after-hours
//! (to 20:00 ET), and nothing downstream distinguished them: of 199,008
//! `MSFT.US` 1m bars, only ~41% were regular-session. A backtest consuming all
//! of them enters and exits in thin pre-market books at prices live trading
//! could not have transacted at, and an `sma_cross` lookback averages illiquid
//! and liquid hours as if they were equivalent observations (`F-2`).
//!
//! Crypto has no session — `BTC-USD.X` trades continuously — so this applies
//! to `us_equity` only, and callers decide by asset class rather than this
//! module guessing from an instrument id.
//!
//! # What this deliberately does NOT model
//!
//! Market holidays and half-days. Neither needs modelling for the use it is
//! put to: on a holiday no bars exist, so filtering removes nothing, and a
//! half-day's early close leaves 13:00–16:00 ET bars that this treats as
//! regular when they are technically after-hours. That residue is small and
//! visible; inventing a holiday calendar without a vendor source would be
//! worse, because it would be wrong silently. `GET /v2/calendar` is the source
//! if that ever matters.

use chrono::{DateTime, Datelike, TimeZone, Timelike, Weekday};
use chrono_tz::America::New_York;

/// Regular session open, Eastern: 09:30.
const OPEN_MINUTES: u32 = 9 * 60 + 30;
/// Regular session close, Eastern: 16:00. A bar OPENING exactly at the close
/// belongs to the next session, so the comparison is strict.
const CLOSE_MINUTES: u32 = 16 * 60;

/// Which bars a consumer will act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// Every bar, whatever the hour. Correct for crypto, and for display
    /// surfaces that should show the fullest series available.
    Any,
    /// US equity regular hours only, 09:30–16:00 Eastern, Monday to Friday.
    UsRegularHours,
}

impl Session {
    /// Whether a bar opening at `ts_ns` is one this session admits.
    pub fn admits(&self, ts_ns: i64) -> bool {
        match self {
            Session::Any => true,
            Session::UsRegularHours => is_us_regular_hours(ts_ns),
        }
    }
}

/// Whether `ts_ns` (Unix nanoseconds, UTC) falls inside the US equity regular
/// session.
///
/// Eastern time is resolved through the tz database rather than a fixed UTC
/// offset, so this is correct across DST: 09:30 ET is 13:30 UTC in summer and
/// 14:30 UTC in winter, and a hardcoded offset would silently admit or exclude
/// an hour of bars for several months a year.
pub fn is_us_regular_hours(ts_ns: i64) -> bool {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    let Some(utc) = DateTime::from_timestamp(secs, nsecs) else {
        // Out of representable range: not a real bar timestamp. Excluding is
        // the fail-closed answer — admitting an unparseable time would let it
        // into a verdict.
        return false;
    };
    let et = New_York.from_utc_datetime(&utc.naive_utc());
    if matches!(et.weekday(), Weekday::Sat | Weekday::Sun) {
        return false;
    }
    let minutes = et.hour() * 60 + et.minute();
    (OPEN_MINUTES..CLOSE_MINUTES).contains(&minutes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn et_ns(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    #[test]
    fn regular_session_boundaries_are_half_open() {
        // 2026-08-13 is a Thursday.
        assert!(!is_us_regular_hours(et_ns(2026, 8, 13, 9, 29)));
        assert!(is_us_regular_hours(et_ns(2026, 8, 13, 9, 30)));
        assert!(is_us_regular_hours(et_ns(2026, 8, 13, 15, 59)));
        // A bar opening exactly at the close belongs to the next session.
        assert!(!is_us_regular_hours(et_ns(2026, 8, 13, 16, 0)));
    }

    #[test]
    fn pre_market_and_after_hours_are_excluded() {
        // The two bands Alpaca actually returns: from 04:00 and to 20:00 ET.
        assert!(!is_us_regular_hours(et_ns(2026, 8, 13, 4, 0)));
        assert!(!is_us_regular_hours(et_ns(2026, 8, 13, 8, 0)));
        assert!(!is_us_regular_hours(et_ns(2026, 8, 13, 19, 59)));
    }

    #[test]
    fn weekends_are_excluded_entirely() {
        // 2026-08-15 Saturday, 2026-08-16 Sunday — midday, so only the
        // weekday rule can exclude them.
        assert!(!is_us_regular_hours(et_ns(2026, 8, 15, 12, 0)));
        assert!(!is_us_regular_hours(et_ns(2026, 8, 16, 12, 0)));
    }

    /// The reason this uses the tz database instead of a fixed offset. 09:30
    /// ET is 13:30 UTC under EDT and 14:30 UTC under EST; a hardcoded -5 or -4
    /// would admit or drop a whole hour of bars for months at a time.
    #[test]
    fn dst_shifts_the_utc_window_and_both_sides_are_correct() {
        assert!(is_us_regular_hours(et_ns(2026, 7, 1, 9, 30)));
        assert!(!is_us_regular_hours(et_ns(2026, 7, 1, 9, 29)));
        assert!(is_us_regular_hours(et_ns(2026, 1, 15, 9, 30)));
        assert!(!is_us_regular_hours(et_ns(2026, 1, 15, 9, 29)));

        // And the UTC instants really do differ by an hour, which is the whole
        // point: same local open, one hour apart in absolute time-of-day.
        let summer_utc_hour = DateTime::from_timestamp(et_ns(2026, 7, 1, 9, 30) / 1_000_000_000, 0)
            .unwrap()
            .hour();
        let winter_utc_hour =
            DateTime::from_timestamp(et_ns(2026, 1, 15, 9, 30) / 1_000_000_000, 0)
                .unwrap()
                .hour();
        assert_eq!(summer_utc_hour, 13);
        assert_eq!(winter_utc_hour, 14);
    }

    #[test]
    fn session_any_admits_everything_including_weekends() {
        assert!(Session::Any.admits(et_ns(2026, 8, 15, 3, 0)));
        assert!(Session::UsRegularHours.admits(et_ns(2026, 8, 13, 10, 0)));
        assert!(!Session::UsRegularHours.admits(et_ns(2026, 8, 13, 3, 0)));
    }
}
