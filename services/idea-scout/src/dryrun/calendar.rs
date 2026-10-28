//! ETF look-through, slice S1 (operator 2026-10-24; design in
//! `docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md`): what the
//! earnings calendar answers before an ETF's holdings' earnings are built on
//! it. One window is asked whole and as its two halves. If the halves list a
//! (symbol, date) the whole does not, the vendor truncates a long window and
//! the scout's lookahead cannot simply grow. The named symbols, an ETF's
//! holdings with ADRs among them, show whether the calendar lists them at
//! all. Pure: the binary's `calendar` command makes the three calls.
//!
//! The first run (2026-10-25) found the vendor's 1,500-row cap (BACKLOG
//! F-47). The calls go through `context_sources::finnhub`, which now splits a
//! full page, so a rerun shows the adapter's answer: a whole window that
//! loses nothing to its halves is the fix working.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Duration, NaiveDate};
use context_sources::{EarningsEvent, ReportTime};
use serde::Serialize;

/// The most (symbol, date) pairs printed for each difference.
const SAMPLE: usize = 10;

/// What one window answered, whole and in halves.
#[derive(Debug, PartialEq, Serialize)]
pub struct CalendarReport {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The first half is `from..=split_at`, the second `split_at + 1..=to`.
    pub split_at: NaiveDate,
    pub whole_rows: usize,
    pub first_half_rows: usize,
    pub second_half_rows: usize,
    /// Distinct (symbol, date) pairs.
    pub whole_distinct: usize,
    pub halves_distinct: usize,
    /// Pairs the halves list and the whole does not: the long window lost them.
    pub only_in_halves: usize,
    pub only_in_halves_sample: Vec<String>,
    /// Pairs the whole lists and neither half does.
    pub only_in_whole: usize,
    pub only_in_whole_sample: Vec<String>,
    /// Each named symbol's events; an empty list means not listed.
    pub symbols: BTreeMap<String, SymbolEvents>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SymbolEvents {
    pub whole: Vec<Listed>,
    pub halves: Vec<Listed>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Listed {
    pub date: NaiveDate,
    pub time: ReportTime,
}

/// The last day of the first half.
pub fn split_at(from: NaiveDate, to: NaiveDate) -> NaiveDate {
    from + Duration::days((to - from).num_days() / 2)
}

fn keys<'a>(events: impl IntoIterator<Item = &'a EarningsEvent>) -> BTreeSet<(String, NaiveDate)> {
    events
        .into_iter()
        .map(|e| (e.symbol.clone(), e.date))
        .collect()
}

fn sample(set: &BTreeSet<(String, NaiveDate)>) -> Vec<String> {
    set.iter()
        .take(SAMPLE)
        .map(|(s, d)| format!("{s}:{d}"))
        .collect()
}

fn listed<'a>(events: impl IntoIterator<Item = &'a EarningsEvent>, symbol: &str) -> Vec<Listed> {
    let mut out: Vec<Listed> = events
        .into_iter()
        .filter(|e| e.symbol == symbol)
        .map(|e| Listed {
            date: e.date,
            time: e.time,
        })
        .collect();
    out.sort_by_key(|l| l.date);
    out.dedup_by_key(|l| l.date);
    out
}

/// The whole window against its halves, and the named symbols in each.
pub fn compare_windows(
    from: NaiveDate,
    to: NaiveDate,
    whole: &[EarningsEvent],
    first: &[EarningsEvent],
    second: &[EarningsEvent],
    symbols: &[String],
) -> CalendarReport {
    let whole_keys = keys(whole);
    let halves_keys = keys(first.iter().chain(second));
    let only_in_halves: BTreeSet<_> = halves_keys.difference(&whole_keys).cloned().collect();
    let only_in_whole: BTreeSet<_> = whole_keys.difference(&halves_keys).cloned().collect();
    let symbols = symbols
        .iter()
        .map(|s| {
            (
                s.clone(),
                SymbolEvents {
                    whole: listed(whole, s),
                    halves: listed(first.iter().chain(second), s),
                },
            )
        })
        .collect();
    CalendarReport {
        from,
        to,
        split_at: split_at(from, to),
        whole_rows: whole.len(),
        first_half_rows: first.len(),
        second_half_rows: second.len(),
        whole_distinct: whole_keys.len(),
        halves_distinct: halves_keys.len(),
        only_in_halves: only_in_halves.len(),
        only_in_halves_sample: sample(&only_in_halves),
        only_in_whole: only_in_whole.len(),
        only_in_whole_sample: sample(&only_in_whole),
        symbols,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn ev(symbol: &str, date: &str, time: ReportTime) -> EarningsEvent {
        EarningsEvent {
            symbol: symbol.into(),
            date: d(date),
            time,
            eps_estimate: None,
            revenue_estimate: None,
            fiscal_quarter: None,
            fiscal_year: None,
            eps_actual: None,
            revenue_actual: None,
        }
    }

    #[test]
    fn the_halves_meet_without_a_gap_or_an_overlap() {
        assert_eq!(split_at(d("2026-10-26"), d("2026-11-24")), d("2026-11-09"));
        assert_eq!(split_at(d("2026-10-26"), d("2026-10-27")), d("2026-10-26"));
        assert_eq!(split_at(d("2026-10-26"), d("2026-10-26")), d("2026-10-26"));
    }

    #[test]
    fn a_truncated_whole_window_shows_what_only_the_halves_list() {
        let whole = [
            ev("INTC", "2026-10-29", ReportTime::AfterClose),
            ev("AMD", "2026-11-04", ReportTime::AfterClose),
        ];
        let first = [
            ev("INTC", "2026-10-29", ReportTime::AfterClose),
            ev("AMD", "2026-11-04", ReportTime::AfterClose),
        ];
        let second = [ev("NVDA", "2026-11-19", ReportTime::AfterClose)];
        let names = ["NVDA".to_string(), "TSM".to_string()];
        let r = compare_windows(
            d("2026-10-26"),
            d("2026-11-24"),
            &whole,
            &first,
            &second,
            &names,
        );
        assert_eq!(
            (r.whole_rows, r.first_half_rows, r.second_half_rows),
            (2, 2, 1)
        );
        assert_eq!((r.whole_distinct, r.halves_distinct), (2, 3));
        assert_eq!(r.only_in_halves, 1);
        assert_eq!(r.only_in_halves_sample, vec!["NVDA:2026-11-19".to_string()]);
        assert_eq!(r.only_in_whole, 0);
        assert!(r.symbols["NVDA"].whole.is_empty());
        assert_eq!(r.symbols["NVDA"].halves[0].date, d("2026-11-19"));
        // Not listed anywhere: both empty, which is what the probe reads.
        assert!(r.symbols["TSM"].whole.is_empty() && r.symbols["TSM"].halves.is_empty());
    }

    #[test]
    fn a_complete_whole_window_differs_in_nothing_and_repeats_count_once() {
        let a = ev("MU", "2026-12-17", ReportTime::AfterClose);
        let whole = [a.clone(), a.clone()];
        let r = compare_windows(d("2026-12-01"), d("2026-12-30"), &whole, &[], &[a], &[]);
        assert_eq!(
            (r.whole_rows, r.whole_distinct, r.halves_distinct),
            (2, 1, 1)
        );
        assert_eq!((r.only_in_halves, r.only_in_whole), (0, 0));
        assert!(r.symbols.is_empty());
    }

    #[test]
    fn a_sample_is_capped() {
        let second: Vec<_> = (1..=15)
            .map(|i| ev(&format!("S{i:02}"), "2026-11-20", ReportTime::Unknown))
            .collect();
        let r = compare_windows(d("2026-10-26"), d("2026-11-24"), &[], &[], &second, &[]);
        assert_eq!(r.only_in_halves, 15);
        assert_eq!(r.only_in_halves_sample.len(), SAMPLE);
        assert_eq!(r.only_in_halves_sample[0], "S01:2026-11-20");
    }
}
