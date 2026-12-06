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
/// Pre-market open, Eastern: 04:00 — the earliest bar Alpaca publishes.
const EXTENDED_OPEN_MINUTES: u32 = 4 * 60;
/// After-hours close, Eastern: 20:00. Strict for the same reason as
/// `CLOSE_MINUTES`.
const EXTENDED_CLOSE_MINUTES: u32 = 20 * 60;

/// Which bars a consumer will act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// Every bar, whatever the hour. Correct for crypto, and for display
    /// surfaces that should show the fullest series available.
    Any,
    /// US equity regular hours only, 09:30–16:00 Eastern, Monday to Friday.
    UsRegularHours,
    /// US equity regular hours PLUS pre-market and after-hours: 04:00–20:00
    /// Eastern, Monday to Friday — the span Alpaca publishes bars for.
    ///
    /// Only a spec that explicitly asks for it is judged on these bars
    /// (`schedule.sessions: extended`), because the thin books they represent
    /// are exactly where a backtest's fill assumptions are least defensible.
    /// The friction charged and the volume gate applied there are the
    /// backtester's answer to that; this type only says which bars exist for
    /// the strategy.
    ///
    /// Alpaca also runs an overnight session (20:00–04:00). It is deliberately
    /// excluded: it spans midnight and two calendar days, which this
    /// weekday-and-minute predicate cannot express without becoming a
    /// different shape of thing, and no strategy has asked for it.
    UsExtendedHours,
}

impl Session {
    /// The session a US-equity spec acts on. `extended` comes from the spec's
    /// own `schedule.sessions`; a spec that never mentions it is `Regular`, so
    /// this returns `UsRegularHours` and nothing changes for it.
    ///
    /// Callers get here from `AnySpec::equity_sessions()`, which returns
    /// `None` for crypto and screens — those take [`Session::Any`]. Keeping
    /// both halves single-sourced is what stops the gate and the live loop
    /// drifting apart.
    pub fn for_equity(extended: bool) -> Session {
        if extended {
            Session::UsExtendedHours
        } else {
            Session::UsRegularHours
        }
    }

    /// Whether a bar opening at `ts_ns` is one this session admits.
    pub fn admits(&self, ts_ns: i64) -> bool {
        match self {
            Session::Any => true,
            Session::UsRegularHours => is_us_regular_hours(ts_ns),
            Session::UsExtendedHours => is_us_extended_hours(ts_ns),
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
    in_et_window(ts_ns, OPEN_MINUTES, CLOSE_MINUTES)
}

/// Whether `ts_ns` is a weekday Eastern time inside `[open, close)` minutes.
/// One implementation, so a second session cannot be given its own subtly
/// different DST or weekend handling.
fn in_et_window(ts_ns: i64, open_minutes: u32, close_minutes: u32) -> bool {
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
    (open_minutes..close_minutes).contains(&minutes)
}

/// The Eastern-time calendar date of `ts_ns`, as days since the Unix epoch.
///
/// The grouping key for "one trading session". Lives here rather than in the
/// caller for this module's founding reason: a second Eastern-date derivation
/// would carry its own DST handling, and two definitions of a session drift
/// apart silently. `F-11`'s gap statistics group bars by this key, so a
/// half-hour DST error would silently pair one session's open against the
/// wrong previous close.
///
/// `None` for a timestamp outside the representable range — fail closed, the
/// same choice `in_et_window` makes, because an unparseable time must not
/// reach a verdict.
pub fn us_session_date(ts_ns: i64) -> Option<i32> {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    let utc = DateTime::from_timestamp(secs, nsecs)?;
    let et = New_York.from_utc_datetime(&utc.naive_utc());
    Some(et.date_naive().num_days_from_ce())
}

/// The trading date a print at `ts_ns` belongs to, as days from CE (the
/// same key as [`us_session_date`]). From 2026-12-06 Nasdaq and NYSE Arca
/// trade a night session, 21:00–04:00 Eastern from Sunday evening, carried
/// on the SIP; a print at or after 20:00 Eastern belongs to the next
/// weekday's session, and a weekend's to Monday's. [`us_session_date`]
/// would file Sunday 21:30 under Sunday and Monday 22:00 under Monday.
///
/// Knows weekends, not holidays: a night print before a holiday is filed
/// under the holiday. `None` out of range, failing closed as
/// [`us_session_date`] does.
pub fn us_trade_date(ts_ns: i64) -> Option<i32> {
    let utc = DateTime::from_timestamp(
        ts_ns.div_euclid(1_000_000_000),
        ts_ns.rem_euclid(1_000_000_000) as u32,
    )?;
    let et = New_York.from_utc_datetime(&utc.naive_utc());
    let mut d = et.date_naive();
    if et.hour() * 60 + et.minute() >= EXTENDED_CLOSE_MINUTES {
        d = d.succ_opt()?;
    }
    while matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
        d = d.succ_opt()?;
    }
    Some(d.num_days_from_ce())
}

/// Whether `ts_ns` falls inside the US equity extended session — pre-market
/// 04:00 through after-hours 20:00 Eastern, weekdays.
///
/// Shares `in_et_window`'s DST handling with the regular-hours predicate for
/// the reason this module exists at all: two definitions of a session drift,
/// and a backtest and a live loop disagreeing about when a strategy may act is
/// the bug class that makes a backtest unfalsifiable.
pub fn is_us_extended_hours(ts_ns: i64) -> bool {
    in_et_window(ts_ns, EXTENDED_OPEN_MINUTES, EXTENDED_CLOSE_MINUTES)
}

/// Whether `ts_ns` falls inside the US equity PRE-MARKET session only —
/// 04:00 through 09:30 Eastern, weekdays. After-hours is excluded.
///
/// Distinct from [`is_us_extended_hours`], which is one undifferentiated
/// 04:00–20:00 band covering both sides of the session. A pre-market scanner
/// needs the difference: the gap it reports is measured against the previous
/// session's close, and that comparison stops meaning anything the moment the
/// regular session opens. Sharing the extended predicate would leave a
/// "pre-market" scanner running all afternoon, still calling the number a gap.
///
/// Shares `in_et_window` with the other two predicates so a third session
/// cannot acquire its own subtly different DST or weekend handling — the
/// reason this module exists at all.
pub fn is_us_pre_market(ts_ns: i64) -> bool {
    in_et_window(ts_ns, EXTENDED_OPEN_MINUTES, OPEN_MINUTES)
}

/// Which US equity trading phase a timestamp falls in.
///
/// Exists so a caller can ask whether two timestamps are in the SAME phase —
/// the question "has the session this order was placed in ended?", which no
/// individual predicate above can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsSessionPhase {
    /// Outside 04:00–20:00 Eastern, or a weekend.
    Closed,
    /// 04:00–09:30 Eastern.
    PreMarket,
    /// 09:30–16:00 Eastern.
    Regular,
    /// 16:00–20:00 Eastern.
    AfterHours,
}

/// The phase containing `ts_ns`.
///
/// Composed from the three predicates above rather than opening a fourth
/// window definition, for the reason this module exists at all: two
/// definitions of a session drift.
///
/// **`Closed` is deliberately not a point in time.** Every overnight and every
/// weekend compares equal, so this alone cannot tell Monday night from
/// Thursday night, and a same-phase answer is NOT proof that little time has
/// passed. Callers pair it with an age bound, which is the bound that carries
/// elapsed time; this one only catches a boundary crossed sooner than that age.
pub fn us_session_phase(ts_ns: i64) -> UsSessionPhase {
    if !is_us_extended_hours(ts_ns) {
        UsSessionPhase::Closed
    } else if is_us_pre_market(ts_ns) {
        UsSessionPhase::PreMarket
    } else if is_us_regular_hours(ts_ns) {
        UsSessionPhase::Regular
    } else {
        UsSessionPhase::AfterHours
    }
}

/// The Eastern-time date of `ts_ns`. `None` out of range.
fn et_date(ts_ns: i64) -> Option<chrono::NaiveDate> {
    let utc = DateTime::from_timestamp(
        ts_ns.div_euclid(1_000_000_000),
        ts_ns.rem_euclid(1_000_000_000) as u32,
    )?;
    Some(New_York.from_utc_datetime(&utc.naive_utc()).date_naive())
}

/// `minutes` past midnight Eastern on `d`, as Unix nanoseconds. The session
/// boundaries (04:00, 09:30, 16:00, 20:00) are never in a DST gap or overlap,
/// which happen at 02:00.
fn et_at(d: chrono::NaiveDate, minutes: u32) -> Option<i64> {
    let local = d.and_hms_opt(minutes / 60, minutes % 60, 0)?;
    New_York
        .from_local_datetime(&local)
        .single()?
        .timestamp_nanos_opt()
}

/// The first weekday instant strictly after `ts_ns` at one of `minutes`
/// (ascending, Eastern) that `accept` takes. Walks at most eight Eastern
/// dates, which spans any weekend.
fn next_weekday_boundary(ts_ns: i64, minutes: &[u32], accept: impl Fn(i64) -> bool) -> Option<i64> {
    let mut d = et_date(ts_ns)?;
    for _ in 0..8 {
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            for &m in minutes {
                let t = et_at(d, m)?;
                if t > ts_ns && accept(t) {
                    return Some(t);
                }
            }
        }
        d = d.succ_opt()?;
    }
    None
}

/// When [`us_session_phase`] at `ts_ns` ends: the next weekday 04:00, 09:30,
/// 16:00 or 20:00 Eastern at which the phase changes. Friday evening's closed
/// phase runs to Monday 04:00.
///
/// The fixed windows only, like everything in this module. On a half day or
/// a holiday the broker's `/v3/clock` `phase_until` is the truth, and a
/// caller that has it uses it; this is the answer when it does not.
pub fn us_session_phase_until(ts_ns: i64) -> Option<i64> {
    let now = us_session_phase(ts_ns);
    next_weekday_boundary(
        ts_ns,
        &[
            EXTENDED_OPEN_MINUTES,
            OPEN_MINUTES,
            CLOSE_MINUTES,
            EXTENDED_CLOSE_MINUTES,
        ],
        |t| us_session_phase(t) != now,
    )
}

/// The next weekday 09:30 Eastern strictly after `ts_ns`. During regular
/// hours that is the next day's open, as the broker's `next_market_open` is.
/// Holidays are not known here.
pub fn us_next_regular_open(ts_ns: i64) -> Option<i64> {
    next_weekday_boundary(ts_ns, &[OPEN_MINUTES], |_| true)
}

/// The next weekday 16:00 Eastern strictly after `ts_ns`. Early closes are
/// not known here.
pub fn us_next_regular_close(ts_ns: i64) -> Option<i64> {
    next_weekday_boundary(ts_ns, &[CLOSE_MINUTES], |_| true)
}

/// How much US regular-session time (09:30–16:00 Eastern, weekdays) lies in
/// `(from_ns, to_ns]`, in seconds.
///
/// The question a stored price has to answer before it may stand in for a
/// current one: how much regular trading has it missed? Overnight, weekend
/// and extended-hours time all count zero, so a Friday close is still current
/// on Saturday, and a bar from 09:31 is not current at 15:59. Holidays are
/// counted as sessions (this module models none), so the error is a price
/// called out of date on a holiday, never one called current after a
/// session it missed.
///
/// `None` when `to_ns < from_ns`, or either end is out of range, or the span
/// covers more than `max_days` Eastern dates: a caller bounds the walk.
pub fn us_regular_secs_between(from_ns: i64, to_ns: i64, max_days: u32) -> Option<i64> {
    if to_ns < from_ns {
        return None;
    }
    let to_et = |ns: i64| {
        let utc = DateTime::from_timestamp(
            ns.div_euclid(1_000_000_000),
            ns.rem_euclid(1_000_000_000) as u32,
        )?;
        Some(New_York.from_utc_datetime(&utc.naive_utc()))
    };
    let (from, to) = (to_et(from_ns)?, to_et(to_ns)?);
    let (first, last) = (from.date_naive(), to.date_naive());
    if (last - first).num_days() > i64::from(max_days) {
        return None;
    }
    let mut total_ns: i64 = 0;
    let mut d = first;
    while d <= last {
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            let (open, close) = (et_at(d, OPEN_MINUTES)?, et_at(d, CLOSE_MINUTES)?);
            let lo = open.max(from_ns);
            let hi = close.min(to_ns);
            if hi > lo {
                total_ns += hi - lo;
            }
        }
        d = d.succ_opt()?;
    }
    Some(total_ns / 1_000_000_000)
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

    // -- phase boundaries (the market session chip, gap #23) -----------

    #[test]
    fn each_phase_ends_at_its_own_boundary() {
        // 2026-08-13 is a Thursday.
        let cases = [
            ((3, 59), (4, 0)),
            ((4, 0), (9, 30)),
            ((9, 29), (9, 30)),
            ((9, 30), (16, 0)),
            ((15, 59), (16, 0)),
            ((16, 0), (20, 0)),
            ((19, 59), (20, 0)),
        ];
        for ((h, m), (uh, um)) in cases {
            assert_eq!(
                us_session_phase_until(et_ns(2026, 8, 13, h, m)),
                Some(et_ns(2026, 8, 13, uh, um)),
                "{h}:{m}"
            );
        }
        // After the evening close, the next morning's pre-market.
        assert_eq!(
            us_session_phase_until(et_ns(2026, 8, 13, 20, 0)),
            Some(et_ns(2026, 8, 14, 4, 0))
        );
    }

    #[test]
    fn friday_evening_runs_to_monday_pre_market() {
        // 2026-08-14 is a Friday.
        let monday = Some(et_ns(2026, 8, 17, 4, 0));
        assert_eq!(us_session_phase_until(et_ns(2026, 8, 14, 20, 0)), monday);
        assert_eq!(us_session_phase_until(et_ns(2026, 8, 15, 12, 0)), monday);
        assert_eq!(us_session_phase_until(et_ns(2026, 8, 16, 23, 59)), monday);
    }

    #[test]
    fn a_weekend_across_a_dst_change_lands_on_monday_local_time() {
        // Spring forward 2026-03-08, fall back 2026-11-01: both Sundays.
        assert_eq!(
            us_session_phase_until(et_ns(2026, 3, 6, 20, 30)),
            Some(et_ns(2026, 3, 9, 4, 0))
        );
        assert_eq!(
            us_session_phase_until(et_ns(2026, 10, 30, 20, 30)),
            Some(et_ns(2026, 11, 2, 4, 0))
        );
        assert_eq!(
            us_next_regular_open(et_ns(2026, 10, 30, 20, 30)),
            Some(et_ns(2026, 11, 2, 9, 30))
        );
    }

    #[test]
    fn next_open_and_close_are_strictly_after() {
        // Thursday 2026-08-13.
        let open = et_ns(2026, 8, 13, 9, 30);
        assert_eq!(us_next_regular_open(open - 1), Some(open));
        assert_eq!(
            us_next_regular_open(open),
            Some(et_ns(2026, 8, 14, 9, 30)),
            "during the session, the next open is tomorrow's"
        );
        assert_eq!(us_next_regular_close(open), Some(et_ns(2026, 8, 13, 16, 0)));
        assert_eq!(
            us_next_regular_close(et_ns(2026, 8, 14, 16, 0)),
            Some(et_ns(2026, 8, 17, 16, 0)),
            "Friday's close at the close is Monday's"
        );
    }

    proptest::proptest! {
        /// The phase holds on `[ts, until)` and changes at `until`, for any
        /// instant 2020-2032.
        #[test]
        fn the_phase_holds_until_it_changes(
            ts in 1_577_836_800_000_000_000_i64..1_956_528_000_000_000_000_i64,
            frac in 0.0f64..1.0,
        ) {
            let until = us_session_phase_until(ts).unwrap();
            proptest::prop_assert!(until > ts);
            proptest::prop_assert!(until - ts <= 4 * 86_400 * 1_000_000_000);
            let phase = us_session_phase(ts);
            proptest::prop_assert_eq!(us_session_phase(until - 1), phase);
            let mid = ts + ((until - ts) as f64 * frac) as i64;
            proptest::prop_assert_eq!(us_session_phase(mid.min(until - 1)), phase);
            proptest::prop_assert_ne!(us_session_phase(until), phase);
        }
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
    fn pre_market_is_the_morning_band_only() {
        // 2026-08-13 is a Thursday.
        assert!(!is_us_pre_market(et_ns(2026, 8, 13, 3, 59)));
        assert!(is_us_pre_market(et_ns(2026, 8, 13, 4, 0)));
        assert!(is_us_pre_market(et_ns(2026, 8, 13, 9, 29)));
        // The open ends pre-market — half-open, like every boundary here.
        assert!(!is_us_pre_market(et_ns(2026, 8, 13, 9, 30)));
    }

    /// The distinction `is_us_extended_hours` cannot make. Both bands are
    /// "extended"; only the morning one is pre-market. A scanner keyed off the
    /// extended predicate would keep running through the afternoon reporting a
    /// "gap" against a close that is no longer the previous session's.
    #[test]
    fn after_hours_is_extended_but_not_pre_market() {
        let after_hours = et_ns(2026, 8, 13, 17, 0);
        assert!(is_us_extended_hours(after_hours));
        assert!(!is_us_pre_market(after_hours));
    }

    #[test]
    fn pre_market_excludes_weekends() {
        // 2026-08-15 is a Saturday. 07:00 ET is inside the band on any weekday,
        // so only the weekday rule can exclude it.
        assert!(!is_us_pre_market(et_ns(2026, 8, 15, 7, 0)));
    }

    /// DST, for the same reason the regular-hours predicate tests it: 04:00 ET
    /// is 08:00 UTC under EDT and 09:00 UTC under EST.
    #[test]
    fn pre_market_open_tracks_dst() {
        assert!(is_us_pre_market(et_ns(2026, 7, 1, 4, 0)));
        assert!(!is_us_pre_market(et_ns(2026, 7, 1, 3, 59)));
        assert!(is_us_pre_market(et_ns(2026, 1, 15, 4, 0)));
        assert!(!is_us_pre_market(et_ns(2026, 1, 15, 3, 59)));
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

    #[test]
    fn extended_hours_admits_pre_market_and_after_hours() {
        let ext = Session::UsExtendedHours;
        // 04:00 ET open boundary, inclusive.
        assert!(ext.admits(et_ns(2026, 8, 17, 4, 0)));
        assert!(ext.admits(et_ns(2026, 8, 17, 7, 30)), "pre-market");
        assert!(ext.admits(et_ns(2026, 8, 17, 12, 0)), "regular hours too");
        assert!(ext.admits(et_ns(2026, 8, 17, 18, 45)), "after-hours");
        // 20:00 ET close is exclusive: a bar OPENING at the close is the next
        // session's, same rule as the regular close.
        assert!(!ext.admits(et_ns(2026, 8, 17, 20, 0)));
    }

    #[test]
    fn extended_hours_excludes_the_overnight_session_and_weekends() {
        let ext = Session::UsExtendedHours;
        assert!(!ext.admits(et_ns(2026, 8, 17, 3, 59)), "before 04:00");
        assert!(
            !ext.admits(et_ns(2026, 8, 17, 22, 0)),
            "overnight, deliberately out"
        );
        assert!(!ext.admits(et_ns(2026, 8, 15, 12, 0)), "Saturday");
        assert!(!ext.admits(et_ns(2026, 8, 16, 12, 0)), "Sunday");
    }

    /// The regular session is a strict subset. If this ever fails, the two
    /// predicates have been given separate definitions — the exact drift this
    /// module exists to prevent.
    #[test]
    fn every_regular_bar_is_also_an_extended_bar() {
        for (h, m) in [(9, 30), (10, 0), (13, 15), (15, 59)] {
            let ts = et_ns(2026, 8, 17, h, m);
            assert!(Session::UsRegularHours.admits(ts));
            assert!(Session::UsExtendedHours.admits(ts), "{h}:{m}");
        }
    }

    /// Winter and summer, because a hardcoded UTC offset would admit or
    /// exclude an hour of bars for months at a time.
    #[test]
    fn the_extended_window_follows_dst() {
        // 04:30 ET is a pre-market bar in both January (EST) and July (EDT).
        assert!(Session::UsExtendedHours.admits(et_ns(2026, 1, 14, 4, 30)));
        assert!(Session::UsExtendedHours.admits(et_ns(2026, 7, 14, 4, 30)));
        // 03:30 ET is outside in both.
        assert!(!Session::UsExtendedHours.admits(et_ns(2026, 1, 14, 3, 30)));
        assert!(!Session::UsExtendedHours.admits(et_ns(2026, 7, 14, 3, 30)));
    }

    /// The four phases, at the minute each begins and the minute before it.
    /// 09:30 is the boundary the extended-order expiry turns on, so it is
    /// pinned on both sides.
    #[test]
    fn the_four_phases_partition_the_trading_day() {
        use UsSessionPhase::*;
        let day = |h, m| us_session_phase(et_ns(2026, 8, 17, h, m));
        assert_eq!(day(3, 59), Closed);
        assert_eq!(day(4, 0), PreMarket);
        assert_eq!(day(9, 29), PreMarket);
        assert_eq!(day(9, 30), Regular);
        assert_eq!(day(15, 59), Regular);
        assert_eq!(day(16, 0), AfterHours);
        assert_eq!(day(19, 59), AfterHours);
        assert_eq!(day(20, 0), Closed);
        // A weekend is Closed at every hour, including ones that would be a
        // session on a weekday.
        assert_eq!(us_session_phase(et_ns(2026, 8, 15, 10, 0)), Closed);
    }

    /// The documented blind spot, asserted rather than left implicit: two
    /// different nights are the same `Closed`. Anything relying on this to
    /// bound elapsed time needs the age bound as well.
    #[test]
    fn closed_does_not_distinguish_one_night_from_another() {
        assert_eq!(
            us_session_phase(et_ns(2026, 8, 17, 22, 0)),
            us_session_phase(et_ns(2026, 8, 20, 22, 0))
        );
    }
    #[test]
    fn regular_secs_count_only_weekday_regular_hours() {
        const DAYS: u32 = 10;
        // Thursday 2026-01-15 and Friday 2026-01-16; Monday 2026-01-19.
        let thu = |h, m| et_ns(2026, 1, 15, h, m);
        let fri = |h, m| et_ns(2026, 1, 16, h, m);
        // Inside one session: plain elapsed time.
        assert_eq!(
            us_regular_secs_between(thu(10, 0), thu(10, 30), DAYS),
            Some(1800)
        );
        // Overnight and pre-market add nothing.
        assert_eq!(
            us_regular_secs_between(thu(19, 59), fri(9, 0), DAYS),
            Some(0)
        );
        // A bar from 09:31 has missed the rest of the session by 15:59.
        assert_eq!(
            us_regular_secs_between(thu(9, 31), thu(15, 59), DAYS),
            Some(6 * 3600 + 28 * 60)
        );
        // A Friday close is current all weekend and through Monday pre-market.
        let sat = et_ns(2026, 1, 17, 12, 0);
        let mon_pre = et_ns(2026, 1, 19, 9, 0);
        assert_eq!(us_regular_secs_between(fri(15, 59), sat, DAYS), Some(60));
        assert_eq!(
            us_regular_secs_between(fri(15, 59), mon_pre, DAYS),
            Some(60)
        );
        // ...and not 15 minutes into Monday's session.
        let mon = et_ns(2026, 1, 19, 9, 45);
        assert_eq!(us_regular_secs_between(fri(20, 0), mon, DAYS), Some(900));
        // A whole missed session counts in full.
        assert_eq!(
            us_regular_secs_between(thu(20, 0), fri(20, 0), DAYS),
            Some(23_400)
        );
    }

    #[test]
    fn regular_secs_follow_dst() {
        // 2026-03-09 is the Monday after the US spring-forward.
        let pre = et_ns(2026, 3, 9, 9, 0);
        let open_plus_10 = et_ns(2026, 3, 9, 9, 40);
        assert_eq!(us_regular_secs_between(pre, open_plus_10, 3), Some(600));
    }

    #[test]
    fn regular_secs_refuse_reversed_or_unbounded_spans() {
        let a = et_ns(2026, 1, 15, 10, 0);
        let b = et_ns(2026, 1, 30, 10, 0);
        assert_eq!(us_regular_secs_between(b, a, 30), None);
        assert_eq!(us_regular_secs_between(a, b, 7), None);
        assert!(us_regular_secs_between(a, b, 30).is_some());
    }
}

#[cfg(test)]
mod session_date_tests {
    use super::*;

    /// Two bars in the same Eastern day share a date even across the UTC
    /// midnight boundary that falls in the middle of a US session.
    #[test]
    fn a_us_session_does_not_split_at_utc_midnight() {
        // 2026-01-15 14:30 UTC = 09:30 ET, and 2026-01-15 20:59 UTC = 15:59 ET.
        let open = 1_768_487_400_000_000_000i64; // 2026-01-15T14:30:00Z
        let close = open + (6 * 3600 + 29 * 60) * 1_000_000_000;
        assert_eq!(us_session_date(open), us_session_date(close));
    }

    /// Consecutive weekdays are consecutive keys, so `windows(2)` over sorted
    /// sessions pairs a close with the NEXT session's open.
    #[test]
    fn consecutive_days_are_consecutive_keys() {
        let day1 = 1_768_487_400_000_000_000i64;
        let day2 = day1 + 24 * 3600 * 1_000_000_000;
        assert_eq!(
            us_session_date(day2).unwrap() - us_session_date(day1).unwrap(),
            1
        );
    }

    /// Every `i64` nanosecond value is representable — `i64::MAX` ns is only
    /// about year 2262 — so the `None` arm cannot be reached from this
    /// signature. It is kept for the same fail-closed posture as
    /// `in_et_window` rather than unwrapping, and asserted to be unreachable
    /// here rather than left as an untested branch someone later "simplifies".
    #[test]
    fn every_i64_nanosecond_timestamp_is_representable() {
        assert!(us_session_date(i64::MAX).is_some());
        assert!(us_session_date(i64::MIN).is_some());
        assert!(us_session_date(0).is_some());
    }

    #[test]
    fn a_night_print_belongs_to_the_next_weekday_session() {
        let ns = |s: &str| {
            s.parse::<DateTime<chrono::Utc>>()
                .unwrap()
                .timestamp_nanos_opt()
                .unwrap()
        };
        let day = |y, m, d| {
            chrono::NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .num_days_from_ce()
        };
        // Sunday 2026-12-06 21:30 ET (EST, UTC-5) is Monday's session.
        assert_eq!(
            us_trade_date(ns("2026-12-07T02:30:00Z")),
            Some(day(2026, 12, 7))
        );
        // Monday 03:00 ET, the same night: Monday.
        assert_eq!(
            us_trade_date(ns("2026-12-07T08:00:00Z")),
            Some(day(2026, 12, 7))
        );
        // Monday 15:00 ET and 19:59 ET: Monday.
        assert_eq!(
            us_trade_date(ns("2026-12-07T20:00:00Z")),
            Some(day(2026, 12, 7))
        );
        assert_eq!(
            us_trade_date(ns("2026-12-08T00:59:00Z")),
            Some(day(2026, 12, 7))
        );
        // Monday 22:00 ET: Tuesday.
        assert_eq!(
            us_trade_date(ns("2026-12-08T03:00:00Z")),
            Some(day(2026, 12, 8))
        );
        // Friday 21:00 ET and Saturday noon: Monday.
        assert_eq!(
            us_trade_date(ns("2026-12-12T02:00:00Z")),
            Some(day(2026, 12, 14))
        );
        assert_eq!(
            us_trade_date(ns("2026-12-12T17:00:00Z")),
            Some(day(2026, 12, 14))
        );
        // The calendar day is unchanged for the old key.
        assert_eq!(
            us_session_date(ns("2026-12-07T02:30:00Z")),
            Some(day(2026, 12, 6))
        );
    }
}
