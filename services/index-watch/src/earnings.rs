//! The constituents' earnings (operator 2026-11-30: earnings first;
//! revenue, margins and valuation backlogged). Finnhub's calendar, read again
//! every `refresh_mins`: estimates before a report, actuals once it is out.
//! The watch stores the index's names and raises one heads-up per report,
//! the session day before it (the broker's calendar) or on the day if it is
//! first seen then: a heavy
//! name reporting inside the desk's 1–5 day horizon is one of the largest
//! known causes of a sharp move in the index, and a 3x fund triples it.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};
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

/// EPS surprises as core-api stores them.
pub fn surprise_rows(
    rows: &[context_sources::finnhub::EpsSurprise],
) -> Vec<contracts::watch::WatchEpsSurprise> {
    rows.iter()
        .map(|r| contracts::watch::WatchEpsSurprise {
            symbol: r.symbol.clone(),
            fiscal_year: r.fiscal_year,
            fiscal_quarter: r.fiscal_quarter,
            period: r.period.to_string(),
            eps_estimate: r.estimate,
            eps_actual: r.actual,
        })
        .collect()
}

fn when(t: &str) -> &'static str {
    match t {
        report_time::BEFORE_OPEN => "BEFORE THE OPEN",
        report_time::AFTER_CLOSE => "AFTER THE CLOSE",
        report_time::DURING_MARKET => "DURING THE SESSION",
        _ => "(TIME NOT GIVEN)",
    }
}

/// One heads-up per report not yet out, dated today or the next session
/// (the broker's calendar; the next weekday when it cannot be read).
/// The dedupe key is the report's, so the one raised the day before stands
/// and the day's own is never raised twice. Notifies the phone only for a
/// name at least `notify_weight` percent of the index.
pub fn heads_up(
    rows: &[WatchEarnings],
    weights: &BTreeMap<String, Decimal>,
    today: NaiveDate,
    next_session: NaiveDate,
    now_ns: i64,
    notify_weight: Decimal,
) -> Vec<NewWatchEvent> {
    let tomorrow = next_session;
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

/// One result per report out (Finnhub has an actual EPS or revenue), dated
/// today or back to the previous session (operator 2026-12-01: "can we add
/// support so i get notifications after the reports"). The window covers an
/// after-close report whose actuals Finnhub fills in the next day, and keeps
/// a first run from replaying older results. Surprises are recomputed here
/// from Finnhub's actual and estimate. Dedupe on the report, so a later
/// revision of the figures is not sent twice. Notifies the phone on the
/// same weight rule as the heads-up.
pub fn results(
    rows: &[WatchEarnings],
    weights: &BTreeMap<String, Decimal>,
    today: NaiveDate,
    prev_session: NaiveDate,
    now_ns: i64,
    notify_weight: Decimal,
) -> Vec<NewWatchEvent> {
    rows.iter()
        .filter(|r| r.eps_actual.is_some() || r.revenue_actual.is_some())
        .filter_map(|r| {
            let date = NaiveDate::parse_from_str(&r.date, "%Y-%m-%d").ok()?;
            if date < prev_session || date > today {
                return None;
            }
            let w = weights.get(&r.symbol).copied()?;
            let verdict = match (r.eps_actual, r.eps_estimate) {
                (Some(a), Some(e)) => verdict(a, e),
                _ => match (r.revenue_actual, r.revenue_estimate) {
                    (Some(a), Some(e)) => verdict(a, e),
                    _ => "REPORTED",
                },
            };
            let eps_title = match (r.eps_actual, r.eps_estimate) {
                (Some(a), Some(e)) => format!(" · EPS {} VS {} EST", a.normalize(), e.normalize()),
                (Some(a), None) => format!(" · EPS {}", a.normalize()),
                _ => String::new(),
            };
            let mut detail = format!("Reported {} {}.", r.date, when(&r.time).to_lowercase());
            if let Some(a) = r.eps_actual {
                detail.push_str(&format!(" EPS {}", a.normalize()));
                if let Some(e) = r.eps_estimate {
                    detail.push_str(&format!(" vs estimate {}{}", e.normalize(), surprise(a, e)));
                }
                detail.push('.');
            }
            if let Some(a) = r.revenue_actual {
                detail.push_str(&format!(" Revenue {}", dollars(a)));
                if let Some(e) = r.revenue_estimate {
                    detail.push_str(&format!(" vs estimate {}{}", dollars(e), surprise(a, e)));
                }
                detail.push('.');
            }
            detail.push_str(" Finnhub's calendar.");
            Some(NewWatchEvent {
                dedupe_key: format!("earnings-result:{}:{}", r.symbol, r.date),
                kind: kind::EARNINGS.into(),
                symbol: r.symbol.clone(),
                severity: severity::WARN.into(),
                title: format!("{} {verdict}{eps_title} · {w}% OF THE INDEX", r.symbol),
                detail,
                url: None,
                observed_at_ns: now_ns,
                notify: w >= notify_weight,
            })
        })
        .collect()
}

fn verdict(actual: Decimal, estimate: Decimal) -> &'static str {
    match actual.cmp(&estimate) {
        std::cmp::Ordering::Greater => "BEAT",
        std::cmp::Ordering::Less => "MISSED",
        std::cmp::Ordering::Equal => "MET ESTIMATES",
    }
}

/// " (+4.1%)", the surprise against the estimate's size; empty for a zero
/// estimate, where a percentage means nothing.
fn surprise(actual: Decimal, estimate: Decimal) -> String {
    if estimate.is_zero() {
        return String::new();
    }
    let pct = ((actual - estimate) / estimate.abs() * Decimal::ONE_HUNDRED)
        .round_dp_with_strategy(1, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
    let sign = if pct.is_sign_negative() { "" } else { "+" };
    format!(" ({sign}{pct}%)")
}

fn dollars(v: Decimal) -> String {
    let billion = Decimal::from(1_000_000_000u64);
    let million = Decimal::from(1_000_000u64);
    if v.abs() >= billion {
        format!("${}B", (v / billion).round_dp(2).normalize())
    } else {
        format!("${}M", (v / million).round_dp(1).normalize())
    }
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
    fn a_heads_up_the_session_before_or_on_the_day_and_never_after_the_report() {
        // Tuesday 2026-12-01.
        let today = d("2026-12-01");
        let rs = vec![
            row("NVDA", "2026-12-02", "after_close", false),
            row("ARM", "2026-12-01", "before_open", false),
            row("NVDA", "2026-11-30", "after_close", true), // out already
            row("NVDA", "2026-12-04", "after_close", false), // too far
        ];
        let ev = heads_up(&rs, &weights(), today, d("2026-12-02"), 1, dec!(2));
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
        let ev = heads_up(&mon, &weights(), fri, d("2026-12-07"), 1, dec!(2));
        assert_eq!(
            ev[0].title,
            "NVDA REPORTS MONDAY BEFORE THE OPEN · 8.21% OF THE INDEX"
        );
    }

    #[test]
    fn a_result_once_out_dated_back_to_the_previous_session_only() {
        // Tuesday 2026-12-01; Monday's after-close report filled in today.
        let today = d("2026-12-01");
        let mut nvda = row("NVDA", "2026-11-30", "after_close", true);
        nvda.revenue_estimate = Some(dec!(57000000000));
        nvda.revenue_actual = Some(dec!(58123000000));
        let rs = vec![
            nvda,
            row("ARM", "2026-12-01", "before_open", true),
            row("NVDA", "2026-11-27", "before_open", true), // before the window
            row("NVDA", "2026-12-02", "after_close", false), // not out
        ];
        let ev = results(&rs, &weights(), today, d("2026-11-30"), 1, dec!(2));
        assert_eq!(ev.len(), 2);
        assert_eq!(
            ev[0].title,
            "NVDA BEAT · EPS 0.85 VS 0.8 EST · 8.21% OF THE INDEX"
        );
        assert_eq!(
            ev[0].detail,
            "Reported 2026-11-30 after the close. EPS 0.85 vs estimate 0.8 (+6.3%). \
             Revenue $58.12B vs estimate $57B (+2.0%). Finnhub's calendar."
        );
        assert_eq!(ev[0].dedupe_key, "earnings-result:NVDA:2026-11-30");
        assert_ne!(
            ev[0].dedupe_key, "earnings:NVDA:2026-11-30",
            "apart from the heads-up"
        );
        assert!(ev[0].notify);
        assert!(!ev[1].notify, "too light to notify; still on the page");
    }

    #[test]
    fn a_miss_and_a_report_without_estimates() {
        let today = d("2026-12-01");
        let mut miss = row("NVDA", "2026-12-01", "before_open", true);
        miss.eps_actual = Some(dec!(-0.10));
        miss.eps_estimate = Some(dec!(-0.05));
        let mut bare = row("ARM", "2026-12-01", "unknown", true);
        bare.eps_estimate = None;
        let ev = results(
            &[miss, bare],
            &weights(),
            today,
            d("2026-11-30"),
            1,
            dec!(2),
        );
        assert_eq!(
            ev[0].title,
            "NVDA MISSED · EPS -0.1 VS -0.05 EST · 8.21% OF THE INDEX"
        );
        assert!(ev[0].detail.contains("(-100"), "{}", ev[0].detail);
        assert_eq!(ev[1].title, "ARM REPORTED · EPS 0.85 · 0.43% OF THE INDEX");
        assert_eq!(
            ev[1].detail,
            "Reported 2026-12-01 (time not given). EPS 0.85. Finnhub's calendar."
        );
    }
}
