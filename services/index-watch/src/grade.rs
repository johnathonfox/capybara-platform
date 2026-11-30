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

use std::collections::BTreeMap;

use chrono::{NaiveDate, TimeZone};
use chrono_tz::America::New_York;
use contracts::watch::{grade_horizon as h, NewGrade};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::board::ny;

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

/// What the grader knows this tick: each symbol's completed closes by
/// session, and each symbol's last trade (time, price).
pub struct Prices<'a> {
    /// Completed sessions, oldest first (the constituents' calendar).
    pub sessions: &'a [NaiveDate],
    pub closes: &'a BTreeMap<String, BTreeMap<NaiveDate, Decimal>>,
    pub live: &'a BTreeMap<String, (i64, Decimal)>,
    pub constituents: &'a [String],
    /// SOXL, priced beside the composite for reference.
    pub fund: &'a str,
}

pub fn due(open: &OpenGrades, p: &Prices, now_ns: i64) -> Vec<NewGrade> {
    let mut out = Vec::new();
    let has = |x: &str| open.graded.iter().any(|g| g == x);
    let (day, minute) = ny(chrono::DateTime::from_timestamp_nanos(open.issued_at_ns));

    if !has(h::H1) && (OPEN..CLOSE).contains(&minute) && minute + 60 < CLOSE {
        let at = open.issued_at_ns + HOUR_NS;
        if now_ns >= at && now_ns - at <= LATE_NS {
            let fresh = |sym: &str| {
                p.live
                    .get(sym)
                    .filter(|(t, _)| *t >= at - LATE_NS)
                    .map(|(_, px)| *px)
            };
            if let Some(fund) = fresh(p.fund) {
                out.push(NewGrade {
                    horizon: h::H1.into(),
                    at_ns: now_ns,
                    price: fund,
                    constituent_prices: p
                        .constituents
                        .iter()
                        .filter_map(|s| fresh(s).map(|px| (s.clone(), px)))
                        .collect(),
                });
            }
        }
    }

    // The first completed session at or after the issue.
    let first = p
        .sessions
        .iter()
        .position(|d| if minute < CLOSE { *d >= day } else { *d > day });
    if let Some(i) = first {
        for (name, k) in [(h::CLOSE, 0usize), (h::D1, 1), (h::D5, 5)] {
            if has(name) {
                continue;
            }
            let Some(session) = p.sessions.get(i + k) else {
                continue;
            };
            let close = |sym: &str| p.closes.get(sym).and_then(|m| m.get(session)).copied();
            if let Some(fund) = close(p.fund) {
                out.push(NewGrade {
                    horizon: name.into(),
                    at_ns: close_ns(*session),
                    price: fund,
                    constituent_prices: p
                        .constituents
                        .iter()
                        .filter_map(|s| close(s).map(|px| (s.clone(), px)))
                        .collect(),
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

    struct World {
        sessions: Vec<NaiveDate>,
        closes: BTreeMap<String, BTreeMap<NaiveDate, Decimal>>,
        live: BTreeMap<String, (i64, Decimal)>,
        constituents: Vec<String>,
    }

    impl World {
        fn new() -> Self {
            let sessions: Vec<NaiveDate> = (1..=10).map(date).collect();
            let mut closes = BTreeMap::new();
            for (sym, base) in [("SOXL", 40), ("NVDA", 100), ("AMD", 50)] {
                closes.insert(
                    sym.to_string(),
                    sessions
                        .iter()
                        .enumerate()
                        .map(|(i, d)| (*d, Decimal::from(base + i as i64 + 1)))
                        .collect(),
                );
            }
            World {
                sessions,
                closes,
                live: BTreeMap::new(),
                constituents: vec!["NVDA".into(), "AMD".into()],
            }
        }

        fn prices(&self) -> Prices<'_> {
            Prices {
                sessions: &self.sessions,
                closes: &self.closes,
                live: &self.live,
                constituents: &self.constituents,
                fund: "SOXL",
            }
        }
    }

    #[test]
    fn the_hour_is_graded_on_time_or_never_with_the_constituents_prices() {
        let mut w = World::new();
        let issued = ns(2026, 12, 1, 10, 0);
        let o = open(issued, &[]);
        let at = ns(2026, 12, 1, 11, 2);
        w.live.insert("SOXL".into(), (at, dec!(41)));
        w.live.insert("NVDA".into(), (at, dec!(102)));
        w.live
            .insert("AMD".into(), (at - 3_600_000_000_000, dec!(49)));
        w.sessions.clear();
        let g = due(&o, &w.prices(), at);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].horizon.as_str(), g[0].price), ("1h", dec!(41)));
        // AMD's last trade is from before the hour: not a price for it.
        assert_eq!(g[0].constituent_prices.len(), 1);
        assert_eq!(g[0].constituent_prices.get("NVDA"), Some(&dec!(102)));
        let early = ns(2026, 12, 1, 10, 50);
        assert!(due(&o, &w.prices(), early).is_empty());
        let late = ns(2026, 12, 1, 11, 30);
        assert!(due(&o, &w.prices(), late).is_empty());
        let o = open(ns(2026, 12, 1, 15, 30), &[]);
        assert!(due(&o, &w.prices(), ns(2026, 12, 1, 16, 31)).is_empty());
    }

    #[test]
    fn the_closes_are_the_issue_days_then_one_and_five_sessions_on() {
        let w = World::new();
        let o = open(ns(2026, 12, 1, 10, 0), &["1h"]);
        let g = due(&o, &w.prices(), ns(2026, 12, 11, 1, 0));
        let got: Vec<(&str, Decimal, Option<&Decimal>)> = g
            .iter()
            .map(|g| {
                (
                    g.horizon.as_str(),
                    g.price,
                    g.constituent_prices.get("NVDA"),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("close", dec!(41), Some(&dec!(101))),
                ("1d", dec!(42), Some(&dec!(102))),
                ("5d", dec!(46), Some(&dec!(106)))
            ]
        );
        assert_eq!(g[0].at_ns, ns(2026, 12, 1, 16, 0));
        let o = open(ns(2026, 12, 1, 18, 0), &[]);
        assert_eq!(
            due(&o, &w.prices(), ns(2026, 12, 11, 1, 0))[0].price,
            dec!(42)
        );
        let mut short = World::new();
        short.sessions.truncate(3);
        let o = open(ns(2026, 12, 1, 10, 0), &["1h", "close"]);
        let g = due(&o, &short.prices(), ns(2026, 12, 4, 1, 0));
        assert_eq!(
            g.iter().map(|g| g.horizon.as_str()).collect::<Vec<_>>(),
            vec!["1d"]
        );
    }
}
