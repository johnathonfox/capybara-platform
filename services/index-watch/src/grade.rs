//! Which grades a recommendation is owed now, and at what SOXL price, pure
//! (DECISIONS 45). The watch posts prices; core-api computes the return and
//! the hit from the price at issue.
//!
//! - `1h`: issued in regular hours with the hour ending before 16:00 ET; the
//!   price is SOXL's last trade at the first tick at or after the hour, if
//!   that tick is within ten minutes of it (otherwise it is never graded:
//!   a late price would grade a different hour).
//! - `close`: the first completed session at or after the issue (the same
//!   day when issued before 16:00 ET), at its close.
//! - `1d` and `5d`: the closes one and five completed sessions after that.

use chrono::{NaiveDate, TimeZone};
use chrono_tz::America::New_York;
use context_sources::DailyBar;
use contracts::watch::{grade_horizon as h, NewGrade};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::board::ny;
use crate::detect::Tick;

/// A recommendation still owed a grade, as core-api lists it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OpenGrades {
    pub id: i64,
    pub action: String,
    pub issued_at_ns: i64,
    pub soxl_price: Decimal,
    pub graded: Vec<String>,
}

const OPEN: u32 = 9 * 60 + 30;
const CLOSE: u32 = 16 * 60;
const HOUR_NS: i64 = 3_600_000_000_000;
const LATE_NS: i64 = 10 * 60_000_000_000;

/// 16:00 New York on `d`, Unix ns.
fn close_ns(d: NaiveDate) -> i64 {
    New_York
        .from_local_datetime(&d.and_hms_opt(16, 0, 0).unwrap_or_default())
        .single()
        .and_then(|t| t.timestamp_nanos_opt())
        .unwrap_or(0)
}

pub fn due(
    open: &OpenGrades,
    soxl_done: &[&DailyBar],
    soxl: Option<&Tick>,
    now_ns: i64,
) -> Vec<NewGrade> {
    let mut out = Vec::new();
    let has = |x: &str| open.graded.iter().any(|g| g == x);
    let (day, minute) = ny(chrono::DateTime::from_timestamp_nanos(open.issued_at_ns));

    if !has(h::H1) && (OPEN..CLOSE).contains(&minute) && minute + 60 < CLOSE {
        let at = open.issued_at_ns + HOUR_NS;
        if let Some(t) = soxl {
            if now_ns >= at && now_ns - at <= LATE_NS && t.at_ns >= at - LATE_NS {
                out.push(NewGrade {
                    horizon: h::H1.into(),
                    at_ns: now_ns,
                    price: t.price,
                });
            }
        }
    }

    // The first completed session at or after the issue.
    let first = soxl_done.iter().position(|b| {
        if minute < CLOSE {
            b.session >= day
        } else {
            b.session > day
        }
    });
    if let Some(i) = first {
        for (name, k) in [(h::CLOSE, 0usize), (h::D1, 1), (h::D5, 5)] {
            if has(name) {
                continue;
            }
            if let Some(b) = soxl_done.get(i + k) {
                out.push(NewGrade {
                    horizon: name.into(),
                    at_ns: close_ns(b.session),
                    price: b.close,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn bar(d: NaiveDate, close: Decimal) -> DailyBar {
        DailyBar {
            symbol: "SOXL".into(),
            session: d,
            open: close,
            high: close,
            low: close,
            close,
            volume: dec!(1),
            vwap: None,
            trades: None,
        }
    }

    fn ns(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> i64 {
        New_York
            .with_ymd_and_hms(y, m, d, hh, mm, 0)
            .single()
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    fn date(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    fn open(at: i64, graded: &[&str]) -> OpenGrades {
        OpenGrades {
            id: 1,
            action: "consider_entry".into(),
            issued_at_ns: at,
            soxl_price: dec!(40),
            graded: graded.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn tick(at: i64, price: Decimal) -> Tick {
        Tick {
            symbol: "SOXL".into(),
            price,
            at_ns: at,
            at_date: date(1),
            at_minute: 0,
            day_volume: None,
        }
    }

    #[test]
    fn the_hour_is_graded_on_time_or_never() {
        let issued = ns(2026, 12, 1, 10, 0);
        let o = open(issued, &[]);
        let at = ns(2026, 12, 1, 11, 2);
        let g = due(&o, &[], Some(&tick(at, dec!(41))), at);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].horizon.as_str(), g[0].price), ("1h", dec!(41)));
        // Too early, then too late.
        let early = ns(2026, 12, 1, 10, 50);
        assert!(due(&o, &[], Some(&tick(early, dec!(41))), early).is_empty());
        let late = ns(2026, 12, 1, 11, 30);
        assert!(due(&o, &[], Some(&tick(late, dec!(41))), late).is_empty());
        // Issued at 15:30: the hour would end after the close.
        let o = open(ns(2026, 12, 1, 15, 30), &[]);
        let at = ns(2026, 12, 1, 16, 31);
        assert!(due(&o, &[], Some(&tick(at, dec!(41))), at).is_empty());
    }

    #[test]
    fn the_closes_are_the_issue_days_then_one_and_five_sessions_on() {
        let bars: Vec<DailyBar> = (1..=10)
            .map(|d| bar(date(d), Decimal::from(40 + d)))
            .collect();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let o = open(ns(2026, 12, 1, 10, 0), &["1h"]);
        let g = due(&o, &refs, None, ns(2026, 12, 11, 1, 0));
        let got: Vec<(&str, Decimal)> = g.iter().map(|g| (g.horizon.as_str(), g.price)).collect();
        assert_eq!(
            got,
            vec![("close", dec!(41)), ("1d", dec!(42)), ("5d", dec!(46))]
        );
        assert_eq!(g[0].at_ns, ns(2026, 12, 1, 16, 0));
        // Issued after the close: the next session's close.
        let o = open(ns(2026, 12, 1, 18, 0), &[]);
        let g = due(&o, &refs, None, ns(2026, 12, 11, 1, 0));
        assert_eq!(g[0].price, dec!(42));
        // Only what is completed so far, and nothing already graded.
        let o = open(ns(2026, 12, 1, 10, 0), &["1h", "close"]);
        let g = due(&o, &refs[..3], None, ns(2026, 12, 4, 1, 0));
        assert_eq!(
            g.iter().map(|g| g.horizon.as_str()).collect::<Vec<_>>(),
            vec!["1d"]
        );
    }
}
