//! The market calendar, as the broker keeps it (operator 2026-12-01: "why
//! doesn't the watch know market holidays and schedules, we have that
//! data"). Read from core-api's `GET /market/calendar` (the broker's
//! `/v2/calendar`) once per New York day. A date it lists is a session day,
//! with its regular hours; a date it does not list is not one. When it cannot
//! be read, callers fall back to weekdays and nothing assumes a holiday.

use std::collections::BTreeSet;

use chrono::{Datelike, Duration, NaiveDate, Weekday};
use contracts::watch::{MarketDay, WatchMarket};

/// The calendar's days for the range it was read for. Inside the range, a
/// date not listed is not a session day; outside it, the calendar says
/// nothing and the weekday rule stands.
#[derive(Debug, Clone)]
pub struct Calendar {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub days: Vec<MarketDay>,
}

impl Calendar {
    pub fn sessions(&self) -> BTreeSet<NaiveDate> {
        self.days
            .iter()
            .filter_map(|d| NaiveDate::parse_from_str(&d.date, "%Y-%m-%d").ok())
            .collect()
    }

    fn day(&self, d: NaiveDate) -> Option<&MarketDay> {
        let s = d.to_string();
        self.days.iter().find(|m| m.date == s)
    }

    /// The first session day after `d` the calendar holds; `None` when the
    /// range ends first.
    pub fn next_session(&self, d: NaiveDate) -> Option<NaiveDate> {
        self.sessions().into_iter().find(|x| *x > d)
    }

    /// The last session day before `d` the calendar holds; `None` when the
    /// range starts later.
    pub fn prev_session(&self, d: NaiveDate) -> Option<NaiveDate> {
        self.sessions().into_iter().rev().find(|x| *x < d)
    }

    /// The session's regular close, minutes after New York midnight (13:00
    /// on a half day); `None` when `d` is not a session the calendar holds.
    pub fn close_minute(&self, d: NaiveDate) -> Option<u32> {
        let m = self.day(d)?;
        let (h, mm) = m.close.split_once(':')?;
        Some(h.parse::<u32>().ok()? * 60 + mm.parse::<u32>().ok()?)
    }

    pub fn covers(&self, d: NaiveDate) -> bool {
        d >= self.from && d <= self.to
    }

    /// Today's session (or none) and the next one, for the board.
    pub fn market(&self, today: NaiveDate) -> WatchMarket {
        WatchMarket {
            today: today.to_string(),
            today_session: self.day(today).cloned(),
            next_session: self.next_session(today).and_then(|d| self.day(d).cloned()),
        }
    }
}

/// The next weekday after `d`: the fallback when the calendar cannot be read.
pub fn next_weekday(d: NaiveDate) -> NaiveDate {
    let mut n = d + Duration::days(1);
    while matches!(n.weekday(), Weekday::Sat | Weekday::Sun) {
        n += Duration::days(1);
    }
    n
}

/// The next session after `d`: the calendar's when it holds one, else the
/// next weekday.
pub fn next_session(cal: Option<&Calendar>, d: NaiveDate) -> NaiveDate {
    cal.and_then(|c| c.next_session(d))
        .unwrap_or_else(|| next_weekday(d))
}

/// The last weekday before `d`: the fallback when the calendar cannot be
/// read.
pub fn prev_weekday(d: NaiveDate) -> NaiveDate {
    let mut p = d - Duration::days(1);
    while matches!(p.weekday(), Weekday::Sat | Weekday::Sun) {
        p -= Duration::days(1);
    }
    p
}

/// The last session before `d`: the calendar's when it holds one, else the
/// last weekday.
pub fn prev_session(cal: Option<&Calendar>, d: NaiveDate) -> NaiveDate {
    cal.and_then(|c| c.prev_session(d))
        .unwrap_or_else(|| prev_weekday(d))
}

/// The last session whose regular close has passed at New York `today`,
/// `minute`: today once its close is behind us, else the session before.
/// The calendar's when it covers today (a half day closes at 13:00), else
/// weekdays closing at 16:00.
pub fn last_closed_session(cal: Option<&Calendar>, today: NaiveDate, minute: u32) -> NaiveDate {
    let close_today = match cal.filter(|c| c.covers(today)) {
        Some(c) => c.close_minute(today),
        None => (!matches!(today.weekday(), Weekday::Sat | Weekday::Sun)).then_some(16 * 60),
    };
    match close_today {
        Some(close) if minute >= close => today,
        _ => prev_session(cal, today),
    }
}

/// Whether `d` is a session day: the calendar's answer when read, else any
/// weekday.
pub fn is_session(cal: Option<&Calendar>, d: NaiveDate) -> bool {
    match cal {
        Some(c) if c.covers(d) => c.day(d).is_some(),
        _ => !matches!(d.weekday(), Weekday::Sat | Weekday::Sun),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The broker's `/v2/calendar` answers, captured on the paper host (see
    /// tests/fixtures/alpaca/PROVENANCE.md), read as core-api serves them.
    fn captured(body: &str, from: &str, to: &str) -> Calendar {
        #[derive(serde::Deserialize)]
        struct Raw {
            date: String,
            open: String,
            close: String,
        }
        let raw: Vec<Raw> = serde_json::from_str(body).unwrap();
        Calendar {
            from: d(from),
            to: d(to),
            days: raw
                .into_iter()
                .map(|r| MarketDay {
                    date: r.date,
                    open: r.open,
                    close: r.close,
                })
                .collect(),
        }
    }

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn thanksgiving_is_skipped_and_the_half_day_is_known() {
        let cal = captured(
            include_str!("../tests/fixtures/alpaca/calendar_2026-11-25_2026-11-30.json"),
            "2026-11-25",
            "2026-11-30",
        );
        // Wednesday's next session is Friday, not Thanksgiving Thursday.
        assert_eq!(next_session(Some(&cal), d("2026-11-25")), d("2026-11-27"));
        assert!(!is_session(Some(&cal), d("2026-11-26")));
        let m = cal.market(d("2026-11-26"));
        assert!(m.today_session.is_none(), "closed today");
        let next = m.next_session.unwrap();
        assert_eq!(next.date, "2026-11-27");
        assert!(next.early_close(), "13:00 close");
        assert!(!cal
            .market(d("2026-11-25"))
            .today_session
            .unwrap()
            .early_close());
        // Friday's last session is Wednesday, not Thanksgiving Thursday.
        assert_eq!(prev_session(Some(&cal), d("2026-11-27")), d("2026-11-25"));
        // The last close: Wednesday's from 16:00, Tuesday's before it, and
        // the half day's (Friday 2026-11-27, 13:00) from 13:00.
        assert_eq!(
            last_closed_session(Some(&cal), d("2026-11-25"), 16 * 60),
            d("2026-11-25")
        );
        assert_eq!(
            last_closed_session(Some(&cal), d("2026-11-25"), 15 * 60 + 59),
            d("2026-11-24")
        );
        assert_eq!(
            last_closed_session(Some(&cal), d("2026-11-27"), 13 * 60 + 5),
            d("2026-11-27")
        );
        // Thanksgiving, all day: Wednesday's.
        assert_eq!(
            last_closed_session(Some(&cal), d("2026-11-26"), 20 * 60),
            d("2026-11-25")
        );
        // Without the calendar: Saturday's is Friday's.
        assert_eq!(
            last_closed_session(None, d("2026-11-28"), 9 * 60),
            d("2026-11-27")
        );
        // Without the calendar, the weekday guess: Monday's is Friday.
        assert_eq!(prev_session(None, d("2026-11-30")), d("2026-11-27"));
        // Without the calendar, the weekday guess lands on the holiday.
        assert_eq!(next_session(None, d("2026-11-25")), d("2026-11-26"));
        // Outside the range read, the calendar says nothing: weekdays stand.
        assert!(is_session(Some(&cal), d("2026-11-24")));
        assert!(!is_session(Some(&cal), d("2026-11-22")), "a Sunday");
    }

    #[test]
    fn christmas_eve_closes_early() {
        let cal = captured(
            include_str!("../tests/fixtures/alpaca/calendar_2026-12-24.json"),
            "2026-12-24",
            "2026-12-24",
        );
        let t = cal.market(d("2026-12-24")).today_session.unwrap();
        assert_eq!(t.close, "13:00");
        assert!(t.early_close());
    }
}
