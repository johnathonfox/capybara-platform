//! The constituents' earnings (operator 2026-11-30: earnings first;
//! revenue, margins and valuation backlogged). Finnhub's calendar, read again
//! every `refresh_mins`: estimates before a report, actuals once it is out.
//! The watch stores the index's names and raises one heads-up per report,
//! the weekday before it or on the day if it is first seen then: a heavy
//! name reporting inside the desk's 1–5 day horizon is one of the largest
//! known causes of a sharp move in the index, and a 3x fund triples it.

use std::collections::BTreeMap;

use chrono::{Datelike, Duration, NaiveDate, Weekday};
use context_sources::{EarningsEvent, ReportTime};
use contracts::watch::{kind, report_time, severity, NewWatchEvent, WatchEarnings};
use rust_decimal::Decimal;

pub fn time_token(t: ReportTime) -> &'static str {
    match t {
        ReportTime::BeforeOpen => report_time::BEFORE_OPEN,
        ReportTime::AfterClose => report_time::AFTER_CLOSE,
        ReportTime::DuringMarket => report_time::DURING_MARKET,
        ReportTime::Unknown => report_time::UNKNOWN,
    }
}

/// The calendar's rows for the index's names.
pub fn rows(events: &[EarningsEvent], weights: &BTreeMap<String, Decimal>) -> Vec<WatchEarnings> {
    events
        .iter()
        .filter(|e| weights.contains_key(&e.symbol))
        .map(|e| WatchEarnings {
            symbol: e.symbol.clone(),
            date: e.date.to_string(),
            time: time_token(e.time).to_string(),
            eps_estimate: e.eps_estimate,
            eps_actual: e.eps_actual,
            revenue_estimate: e.revenue_estimate,
            revenue_actual: e.revenue_actual,
            fiscal_quarter: e.fiscal_quarter,
            fiscal_year: e.fiscal_year,
        })
        .collect()
}

/// The next weekday after `d` (Friday → Monday). Holidays are not known
/// here; a report after one is announced a day early, never late.
pub fn next_weekday(d: NaiveDate) -> NaiveDate {
    let mut n = d + Duration::days(1);
    while matches!(n.weekday(), Weekday::Sat | Weekday::Sun) {
        n += Duration::days(1);
    }
    n
}

fn when(t: &str) -> &'static str {
    match t {
        report_time::BEFORE_OPEN => "BEFORE THE OPEN",
        report_time::AFTER_CLOSE => "AFTER THE CLOSE",
        report_time::DURING_MARKET => "DURING THE SESSION",
        _ => "(TIME NOT GIVEN)",
    }
}

/// One heads-up per report not yet out, dated today or the next weekday.
/// The dedupe key is the report's, so the one raised the day before stands
/// and the day's own is never raised twice. Notifies the phone only for a
/// name at least `notify_weight` percent of the index.
pub fn heads_up(
    rows: &[WatchEarnings],
    weights: &BTreeMap<String, Decimal>,
    today: NaiveDate,
    now_ns: i64,
    notify_weight: Decimal,
) -> Vec<NewWatchEvent> {
    let tomorrow = next_weekday(today);
    rows.iter()
        .filter(|r| r.eps_actual.is_none() && r.revenue_actual.is_none())
        .filter_map(|r| {
            let date = NaiveDate::parse_from_str(&r.date, "%Y-%m-%d").ok()?;
            let day = if date == today {
                "TODAY".to_string()
            } else if date == tomorrow {
                if tomorrow == today + Duration::days(1) {
                    "TOMORROW".to_string()
                } else {
                    date.format("%A").to_string().to_uppercase()
                }
            } else {
                return None;
            };
            let w = weights.get(&r.symbol).copied()?;
            let est = r
                .eps_estimate
                .map(|e| format!("EPS estimate {e}"))
                .unwrap_or_else(|| "no EPS estimate".into());
            Some(NewWatchEvent {
                dedupe_key: format!("earnings:{}:{}", r.symbol, r.date),
                kind: kind::EARNINGS.into(),
                symbol: r.symbol.clone(),
                severity: severity::WARN.into(),
                title: format!(
                    "{} REPORTS {day} {} · {w}% OF THE INDEX",
                    r.symbol,
                    when(&r.time)
                ),
                detail: format!("Earnings {} ({est}). Finnhub's calendar.", r.date),
                url: None,
                observed_at_ns: now_ns,
                notify: w >= notify_weight,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn weights() -> BTreeMap<String, Decimal> {
        [
            ("NVDA".to_string(), dec!(8.21)),
            ("ARM".to_string(), dec!(0.43)),
        ]
        .into_iter()
        .collect()
    }

    fn row(sym: &str, date: &str, time: &str, actual: bool) -> WatchEarnings {
        WatchEarnings {
            symbol: sym.into(),
            date: date.into(),
            time: time.into(),
            eps_estimate: Some(dec!(0.80)),
            eps_actual: actual.then_some(dec!(0.85)),
            revenue_estimate: None,
            revenue_actual: None,
            fiscal_quarter: None,
            fiscal_year: None,
        }
    }

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn only_the_index_names_are_kept() {
        let ev = |s: &str| EarningsEvent {
            symbol: s.into(),
            date: d("2026-12-03"),
            time: ReportTime::AfterClose,
            eps_estimate: None,
            revenue_estimate: None,
            fiscal_quarter: None,
            fiscal_year: None,
            eps_actual: None,
            revenue_actual: None,
        };
        let r = rows(&[ev("NVDA"), ev("AAPL")], &weights());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].time, "after_close");
    }

    #[test]
    fn a_heads_up_the_weekday_before_or_on_the_day_and_never_after_the_report() {
        // Tuesday 2026-12-01.
        let today = d("2026-12-01");
        let rs = vec![
            row("NVDA", "2026-12-02", "after_close", false),
            row("ARM", "2026-12-01", "before_open", false),
            row("NVDA", "2026-11-30", "after_close", true), // out already
            row("NVDA", "2026-12-04", "after_close", false), // too far
        ];
        let ev = heads_up(&rs, &weights(), today, 1, dec!(2));
        assert_eq!(ev.len(), 2);
        assert_eq!(
            ev[0].title,
            "NVDA REPORTS TOMORROW AFTER THE CLOSE · 8.21% OF THE INDEX"
        );
        assert_eq!(ev[0].dedupe_key, "earnings:NVDA:2026-12-02");
        assert!(ev[0].notify, "heavy enough for the phone");
        assert_eq!(
            ev[1].title,
            "ARM REPORTS TODAY BEFORE THE OPEN · 0.43% OF THE INDEX"
        );
        assert!(!ev[1].notify, "too light to notify; still on the page");
        // A Friday names Monday's report by its day.
        let fri = d("2026-12-04");
        let mon = vec![row("NVDA", "2026-12-07", "before_open", false)];
        let ev = heads_up(&mon, &weights(), fri, 1, dec!(2));
        assert_eq!(
            ev[0].title,
            "NVDA REPORTS MONDAY BEFORE THE OPEN · 8.21% OF THE INDEX"
        );
    }
}
