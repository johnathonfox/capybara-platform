//! Live-built bars against Alpaca's REST bars for the same minutes (BACKLOG
//! `F-25`). This module only counts: the backfill writes with `ON CONFLICT DO
//! NOTHING`, so a minute the consolidator already built keeps its live bar,
//! and this is the one place the two are seen side by side. With
//! `--repair-live` the backfill then replaces each differing minute this
//! returns with REST's bar (`F-36`, `main::replace_live_bars`); a replaced
//! bar is no longer counted as live, so the next night's overlap does not
//! count it again.
//!
//! A live bar applies Alpaca's own minute-bar condition rules
//! (`marketdata::eligibility`), so the two should agree. Expected exceptions
//! are worth knowing before reading a tally:
//! - the minute a feed-handlers pod restarted, or the stream reconnected, can
//!   be short a few prints;
//! - a correction or cancel Alpaca applied after the live bar was written is
//!   in the REST bar, and in the live one only if the stream delivered it.
//!
//! Equities on SIP only. Alpaca's crypto bars fill a quiet minute from quote
//! midpoints, so they are a different thing from a trade-built bar.
//!
//! A differing minute is classed two ways, so one night's log says why live
//! bars are apart rather than only how often:
//! - by direction ([`Tally::add`]): the live bar is short of prints, long, apart
//!   on a price alone, or mixed;
//! - by what md_trades holds for it ([`Tally::attribute`]): more volume prints
//!   than the live bar folded means the prints reached the platform after the
//!   bar had closed (a late print, or a reconnect's backfill: the aggregator
//!   refuses both for an emitted minute); no more means they never arrived.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::bars::BarRow;

/// How many differing minutes a tally keeps verbatim.
const EXAMPLES: usize = 5;
/// How many differing minutes a tally lists by time, to set beside restarts
/// and reconnects.
const MINUTES_LISTED: usize = 120;

/// One instrument's comparison, accumulated page by page.
#[derive(Debug, Default, PartialEq)]
pub struct Tally {
    /// Minutes with both a live and a REST bar.
    pub compared: u64,
    /// ... of which every field agrees.
    pub matched: u64,
    pub differed: u64,
    /// REST minutes with no live bar (before the live stream, or a gap).
    pub rest_only: u64,
    /// Live minutes inside a page's span that REST has no bar for.
    pub live_only: u64,
    /// Differing minutes whose live volume and trade count are at or below
    /// REST's: prints missing from the live bar.
    pub short: u64,
    /// ... at or above REST's: prints REST does not count.
    pub long: u64,
    /// ... equal to REST's, with a price apart.
    pub price_only: u64,
    /// ... one above REST's and the other below.
    pub mixed: u64,
    /// Differing minutes for which md_trades holds more volume prints than
    /// the live bar folded: they arrived after it closed.
    pub stored_beyond_bar: u64,
    /// ... exactly as many: the missing prints never arrived.
    pub stored_as_bar: u64,
    /// ... fewer: md_trades is short of the bar itself.
    pub stored_below_bar: u64,
    /// The first [`MINUTES_LISTED`] differing minutes (`ts_open_ns`).
    pub minutes: Vec<i64>,
    /// The first few differing minutes, field by field.
    pub examples: Vec<String>,
}

impl Tally {
    /// Fold one REST page and the live bars stored over its span. Returns
    /// the page's differing minutes (`ts_open_ns`), for [`Tally::attribute`].
    pub fn add(&mut self, rest: &[BarRow], live: &[BarRow]) -> Vec<i64> {
        let mut live: BTreeMap<i64, &BarRow> = live.iter().map(|b| (b.ts_open_ns, b)).collect();
        let mut differing = Vec::new();
        for r in rest {
            let Some(l) = live.remove(&r.ts_open_ns) else {
                self.rest_only += 1;
                continue;
            };
            self.compared += 1;
            match diff(r, l) {
                None => self.matched += 1,
                Some(d) => {
                    self.differed += 1;
                    *match direction(r, l) {
                        Direction::Short => &mut self.short,
                        Direction::Long => &mut self.long,
                        Direction::PriceOnly => &mut self.price_only,
                        Direction::Mixed => &mut self.mixed,
                    } += 1;
                    if self.minutes.len() < MINUTES_LISTED {
                        self.minutes.push(r.ts_open_ns);
                    }
                    if self.examples.len() < EXAMPLES {
                        self.examples.push(format!("{}: {d}", r.ts_open_ns));
                    }
                    differing.push(r.ts_open_ns);
                }
            }
        }
        self.live_only += live.len() as u64;
        differing
    }

    /// Class one differing minute by the volume prints md_trades holds for
    /// it (`stored`, counted as a bar counts them) against the count the live
    /// bar folded when it was emitted (`folded`).
    pub fn attribute(&mut self, stored: i64, folded: i64) {
        *match stored.cmp(&folded) {
            Ordering::Greater => &mut self.stored_beyond_bar,
            Ordering::Equal => &mut self.stored_as_bar,
            Ordering::Less => &mut self.stored_below_bar,
        } += 1;
    }

    /// [`Tally::minutes`] as UTC `MM-DDTHH:MM`, the form the log prints.
    pub fn minutes_utc(&self) -> Vec<String> {
        self.minutes
            .iter()
            .map(|&ns| {
                chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(ns)
                    .format("%m-%dT%H:%M")
                    .to_string()
            })
            .collect()
    }
}

/// Which way a differing live bar stands from REST's, by volume and count.
#[derive(Debug, PartialEq)]
enum Direction {
    Short,
    Long,
    PriceOnly,
    Mixed,
}

fn direction(rest: &BarRow, live: &BarRow) -> Direction {
    use Ordering::{Equal, Greater, Less};
    match (
        live.volume.cmp(&rest.volume),
        live.trade_count.cmp(&rest.trade_count),
    ) {
        (Equal, Equal) => Direction::PriceOnly,
        (Less | Equal, Less | Equal) => Direction::Short,
        (Greater | Equal, Greater | Equal) => Direction::Long,
        _ => Direction::Mixed,
    }
}

/// The fields on which `live` differs from `rest`, as `field live/rest`.
/// Decimals compare by value, so `101.20` equals `101.2`.
fn diff(rest: &BarRow, live: &BarRow) -> Option<String> {
    let mut out = Vec::new();
    let mut field = |name: &str, l: String, r: String, same: bool| {
        if !same {
            out.push(format!("{name} {l}/{r}"));
        }
    };
    field(
        "open",
        live.open.to_string(),
        rest.open.to_string(),
        live.open == rest.open,
    );
    field(
        "high",
        live.high.to_string(),
        rest.high.to_string(),
        live.high == rest.high,
    );
    field(
        "low",
        live.low.to_string(),
        rest.low.to_string(),
        live.low == rest.low,
    );
    field(
        "close",
        live.close.to_string(),
        rest.close.to_string(),
        live.close == rest.close,
    );
    field(
        "volume",
        live.volume.to_string(),
        rest.volume.to_string(),
        live.volume == rest.volume,
    );
    field(
        "trades",
        live.trade_count.to_string(),
        rest.trade_count.to_string(),
        live.trade_count == rest.trade_count,
    );
    (!out.is_empty()).then(|| out.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(ts: i64, o: &str, h: &str, l: &str, c: &str, v: &str, n: i64) -> BarRow {
        BarRow {
            ts_open_ns: ts,
            open: o.parse().unwrap(),
            high: h.parse().unwrap(),
            low: l.parse().unwrap(),
            close: c.parse().unwrap(),
            volume: v.parse().unwrap(),
            trade_count: n,
        }
    }

    #[test]
    fn matching_differing_and_unpaired_minutes_are_counted() {
        let rest = [
            bar(1, "100", "101", "99", "100.5", "500", 12),
            bar(2, "100.5", "102", "100", "101.2", "300", 7),
            bar(3, "101", "101", "101", "101", "10", 1),
        ];
        let live = [
            // Same values, different scale: a match.
            bar(1, "100.00", "101", "99.0", "100.50", "500", 12),
            // An odd lot folded into the low, and one print short.
            bar(2, "100.5", "102", "99.5", "101.2", "290", 6),
            // A live minute REST does not have.
            bar(4, "1", "1", "1", "1", "1", 1),
        ];
        let mut t = Tally::default();
        assert_eq!(t.add(&rest, &live), [2]);
        assert_eq!(
            t,
            Tally {
                compared: 2,
                matched: 1,
                differed: 1,
                rest_only: 1,
                live_only: 1,
                short: 1,
                minutes: vec![2],
                examples: vec!["2: low 99.5/100, volume 290/300, trades 6/7".into()],
                ..Tally::default()
            }
        );
    }

    #[test]
    fn a_differing_minute_is_classed_by_direction() {
        let rest = [
            bar(1, "10", "10", "10", "10", "100", 5),
            bar(2, "10", "10", "10", "10", "100", 5),
            bar(3, "10", "10", "10", "10", "100", 5),
            bar(4, "10", "10", "10", "10", "100", 5),
            bar(5, "10", "10", "10", "10", "100", 5),
            bar(6, "10", "10", "10", "10", "100", 5),
        ];
        let live = [
            // Short: both below, or one below and one equal.
            bar(1, "10", "10", "10", "10", "90", 4),
            bar(2, "10", "10", "10", "10", "90", 5),
            // Long: both above, or one above and one equal.
            bar(3, "10", "10", "10", "10", "110", 6),
            bar(4, "10", "10", "10", "10", "100", 6),
            // A price alone.
            bar(5, "10", "11", "10", "10", "100", 5),
            // Volume above, count below.
            bar(6, "10", "10", "10", "10", "110", 4),
        ];
        let mut t = Tally::default();
        assert_eq!(t.add(&rest, &live), [1, 2, 3, 4, 5, 6]);
        assert_eq!((t.short, t.long, t.price_only, t.mixed), (2, 2, 1, 1));
        assert_eq!(t.differed, 6);
    }

    #[test]
    fn a_differing_minute_is_classed_by_what_md_trades_holds() {
        let mut t = Tally::default();
        // Prints stored after the bar closed.
        t.attribute(12, 10);
        // Never stored: md_trades holds what the bar folded.
        t.attribute(10, 10);
        t.attribute(0, 0);
        // md_trades short of the bar itself.
        t.attribute(9, 10);
        assert_eq!(
            (t.stored_beyond_bar, t.stored_as_bar, t.stored_below_bar),
            (1, 2, 1)
        );
    }

    #[test]
    fn minutes_print_as_utc_and_stop_at_their_cap() {
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp_nanos_opt()
                .unwrap()
        };
        let first = at("2026-10-14T16:32:00Z");
        let rest: Vec<BarRow> = (0..MINUTES_LISTED as i64 + 3)
            .map(|i| bar(first + i * 60_000_000_000, "1", "1", "1", "1", "2", 1))
            .collect();
        let live: Vec<BarRow> = rest
            .iter()
            .map(|r| bar(r.ts_open_ns, "1", "1", "1", "1", "1", 1))
            .collect();
        let mut t = Tally::default();
        let differing = t.add(&rest, &live);
        // Every differing minute goes back for attribution; the list is capped.
        assert_eq!(differing.len(), MINUTES_LISTED + 3);
        assert_eq!(t.minutes.len(), MINUTES_LISTED);
        assert_eq!(t.minutes_utc()[..2], ["10-14T16:32", "10-14T16:33"]);
    }

    #[test]
    fn examples_stop_at_the_cap_but_the_counts_do_not() {
        let rest: Vec<BarRow> = (0..8).map(|i| bar(i, "1", "1", "1", "1", "2", 1)).collect();
        let live: Vec<BarRow> = (0..8).map(|i| bar(i, "1", "1", "1", "1", "1", 1)).collect();
        let mut t = Tally::default();
        t.add(&rest, &live);
        assert_eq!((t.compared, t.differed), (8, 8));
        assert_eq!(t.examples.len(), EXAMPLES);
    }
}
