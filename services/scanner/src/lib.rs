//! Scanner: rank the whole tradable US equity universe by the size of its move
//! and publish one board per window of the session day (#227):
//!
//! - **pre-market**, 04:00–09:30 ET: the gap against the previous close;
//! - **regular**, 09:30–16:00 ET: the same change, now inside the session;
//! - **after-hours**, 16:00–20:00 ET: the move against TODAY's close.
//!
//! The hours are the vendor calendar's for that day, so an early close (13:00,
//! after-hours to 17:00) moves the windows with it.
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

use chrono::{DateTime, TimeZone, Timelike};
use chrono_tz::America::New_York;
use serde::Serialize;

pub mod config;
pub mod facts;
pub mod halts;
pub mod massive;
pub mod publish;
pub mod rank;
pub mod sector;
pub mod specs;
pub mod universe;
pub mod vendor;

/// The part of a session day a board covers. Each window is published under
/// its own key, so a reader never mistakes one window's number for another's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Window {
    #[serde(rename = "premarket")]
    PreMarket,
    #[serde(rename = "regular")]
    Regular,
    #[serde(rename = "afterhours")]
    AfterHours,
}

impl Window {
    pub const ALL: [Window; 3] = [Window::PreMarket, Window::Regular, Window::AfterHours];

    /// The name on the wire, in the Redis key and in core-api's route.
    pub fn as_str(self) -> &'static str {
        match self {
            Window::PreMarket => "premarket",
            Window::Regular => "regular",
            Window::AfterHours => "afterhours",
        }
    }

    /// The Redis key this window's board is published under. core-api's
    /// `scanner::window_key` holds the same three strings; each side's tests
    /// pin them.
    pub fn key(self) -> &'static str {
        match self {
            Window::PreMarket => "scan:premarket:latest",
            Window::Regular => "scan:regular:latest",
            Window::AfterHours => "scan:afterhours:latest",
        }
    }
}

/// One session day's hours as the vendor calendar states them, in minutes
/// after midnight Eastern.
///
/// From the calendar rather than constants because the calendar is the only
/// source that knows an early close. On 2026-11-27 it says `close` 13:00 and
/// `session_close` 1700 (captured, `tests/fixtures/alpaca`): with fixed hours
/// the 13:00–16:00 stretch would publish a "regular" board for a closed
/// market, and the after-hours board would start three hours late.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionHours {
    extended_open: u32,
    open: u32,
    close: u32,
    extended_close: u32,
}

impl SessionHours {
    /// `None` unless the four times are in order and inside one day: hours
    /// that are not cannot be divided into windows, and guessing which one is
    /// wrong would label a board with the wrong window.
    pub fn new(extended_open: u32, open: u32, close: u32, extended_close: u32) -> Option<Self> {
        (extended_open <= open && open < close && close <= extended_close && extended_close <= 1440)
            .then_some(Self {
                extended_open,
                open,
                close,
                extended_close,
            })
    }

    /// The window containing `minutes` after midnight Eastern, if any. Each
    /// window starts at its own minute and ends before the next one's: 09:30
    /// is regular and 16:00 is after-hours.
    pub fn window_at(&self, minutes: u32) -> Option<Window> {
        if (self.extended_open..self.open).contains(&minutes) {
            Some(Window::PreMarket)
        } else if (self.open..self.close).contains(&minutes) {
            Some(Window::Regular)
        } else if (self.close..self.extended_close).contains(&minutes) {
            Some(Window::AfterHours)
        } else {
            None
        }
    }

    /// The minute `window` opens.
    pub fn opens(&self, window: Window) -> u32 {
        match window {
            Window::PreMarket => self.extended_open,
            Window::Regular => self.open,
            Window::AfterHours => self.close,
        }
    }
}

/// Minutes after midnight Eastern for `ts_ns`, through the tz database (09:30
/// ET is 13:30Z in summer and 14:30Z in winter). `None` outside chrono's range.
pub fn et_minutes(ts_ns: i64) -> Option<u32> {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    let utc = DateTime::from_timestamp(secs, nsecs)?;
    let et = New_York.from_utc_datetime(&utc.naive_utc());
    Some(et.hour() * 60 + et.minute())
}

/// Which window a pass at `now_ns` should publish, if any.
///
/// `today` is the calendar's entry for the Eastern date of `now_ns`, `None`
/// when that date has no session. Both halves are required and neither
/// implies the other: the clock reads 07:00 on Christmas morning too, and the
/// calendar says "session" at 22:00. `/v2/clock`'s `is_open` cannot substitute
/// for either — it is `false` at 04:00 on an ordinary weekday exactly as it is
/// on a holiday.
pub fn should_scan(now_ns: i64, today: Option<&SessionHours>) -> Option<Window> {
    today?.window_at(et_minutes(now_ns)?)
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

    /// 2026-10-16 as the calendar states it (`calendar_2026-10-16.json`).
    fn full_day() -> SessionHours {
        SessionHours::new(4 * 60, 9 * 60 + 30, 16 * 60, 20 * 60).unwrap()
    }

    /// 2026-11-27 and 2026-12-24: `close` 13:00, `session_close` 1700.
    fn early_close() -> SessionHours {
        SessionHours::new(4 * 60, 9 * 60 + 30, 13 * 60, 17 * 60).unwrap()
    }

    fn at(day: (i32, u32, u32), h: u32, min: u32, hours: Option<&SessionHours>) -> Option<Window> {
        should_scan(et_ns(day.0, day.1, day.2, h, min), hours)
    }

    const FRI: (i32, u32, u32) = (2026, 10, 16);

    #[test]
    fn each_window_opens_on_its_own_minute() {
        let d = full_day();
        assert_eq!(at(FRI, 3, 59, Some(&d)), None);
        assert_eq!(at(FRI, 4, 0, Some(&d)), Some(Window::PreMarket));
        assert_eq!(at(FRI, 9, 29, Some(&d)), Some(Window::PreMarket));
        assert_eq!(at(FRI, 9, 30, Some(&d)), Some(Window::Regular));
        assert_eq!(at(FRI, 15, 59, Some(&d)), Some(Window::Regular));
        assert_eq!(at(FRI, 16, 0, Some(&d)), Some(Window::AfterHours));
        assert_eq!(at(FRI, 19, 59, Some(&d)), Some(Window::AfterHours));
        assert_eq!(at(FRI, 20, 0, Some(&d)), None);
    }

    /// The case the market calendar exists for: the clock reads pre-market,
    /// regular and after-hours on a holiday exactly as on a session day.
    #[test]
    fn a_day_without_a_session_has_no_window_at_any_hour() {
        // 2026-11-26, Thanksgiving: absent from the captured calendar.
        for (h, m) in [(7, 0), (9, 30), (12, 0), (16, 0), (18, 0)] {
            assert_eq!(at((2026, 11, 26), h, m, None), None, "{h}:{m:02}");
        }
    }

    /// On an early close the regular board stops at 13:00 and after-hours runs
    /// 13:00 to 17:00. Fixed hours would call 14:00 "regular" for a market
    /// that has closed. 2026-12-24 is also EST, so this crosses the DST edge.
    #[test]
    fn an_early_close_moves_the_after_hours_window_with_it() {
        let d = early_close();
        for day in [(2026, 11, 27), (2026, 12, 24)] {
            assert_eq!(at(day, 12, 59, Some(&d)), Some(Window::Regular));
            assert_eq!(at(day, 13, 0, Some(&d)), Some(Window::AfterHours));
            assert_eq!(at(day, 14, 0, Some(&d)), Some(Window::AfterHours));
            assert_eq!(at(day, 16, 59, Some(&d)), Some(Window::AfterHours));
            assert_eq!(at(day, 17, 0, Some(&d)), None);
        }
    }

    /// 09:30 ET is 13:30Z in summer and 14:30Z in winter. A fixed offset would
    /// put a winter 09:00 inside the regular window.
    #[test]
    fn the_windows_follow_eastern_time_across_daylight_saving() {
        let d = full_day();
        // 2026-12-14 (EST): 14:00Z is 09:00 ET, still pre-market.
        let winter = chrono::Utc
            .with_ymd_and_hms(2026, 12, 14, 14, 0, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap();
        assert_eq!(should_scan(winter, Some(&d)), Some(Window::PreMarket));
        // 2026-10-14 (EDT): 14:00Z is 10:00 ET, regular.
        let summer = chrono::Utc
            .with_ymd_and_hms(2026, 10, 14, 14, 0, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap();
        assert_eq!(should_scan(summer, Some(&d)), Some(Window::Regular));
    }

    #[test]
    fn hours_out_of_order_are_refused() {
        assert!(
            SessionHours::new(240, 570, 570, 1200).is_none(),
            "no regular session"
        );
        assert!(
            SessionHours::new(600, 570, 960, 1200).is_none(),
            "opens before pre-market"
        );
        assert!(
            SessionHours::new(240, 570, 960, 900).is_none(),
            "extended closes first"
        );
        assert!(
            SessionHours::new(240, 570, 960, 1441).is_none(),
            "past midnight"
        );
    }

    #[test]
    fn each_window_opens_where_the_one_before_it_ends() {
        let d = early_close();
        assert_eq!(d.opens(Window::PreMarket), 240);
        assert_eq!(d.opens(Window::Regular), 570);
        assert_eq!(d.opens(Window::AfterHours), 780);
    }

    /// core-api serves these keys by window name; the two lists must agree.
    #[test]
    fn each_window_has_its_own_key_and_name() {
        let keys: Vec<_> = Window::ALL.iter().map(|w| w.key()).collect();
        assert_eq!(
            keys,
            [
                "scan:premarket:latest",
                "scan:regular:latest",
                "scan:afterhours:latest"
            ]
        );
        for w in Window::ALL {
            assert_eq!(
                serde_json::to_string(&w).unwrap(),
                format!("\"{}\"", w.as_str())
            );
            assert_eq!(w.key(), format!("scan:{}:latest", w.as_str()));
        }
    }
}
