//! Live-built bars against Alpaca's REST bars for the same minutes (BACKLOG
//! `F-25`). Read-only: the backfill writes with `ON CONFLICT DO NOTHING`, so
//! a minute the consolidator already built keeps its live bar, and this is
//! the one place the two are seen side by side.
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

use std::collections::BTreeMap;

use crate::bars::BarRow;

/// How many differing minutes a tally keeps verbatim.
const EXAMPLES: usize = 5;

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
    /// The first few differing minutes, field by field.
    pub examples: Vec<String>,
}

impl Tally {
    /// Fold one REST page and the live bars stored over its span.
    pub fn add(&mut self, rest: &[BarRow], live: &[BarRow]) {
        let mut live: BTreeMap<i64, &BarRow> = live.iter().map(|b| (b.ts_open_ns, b)).collect();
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
                    if self.examples.len() < EXAMPLES {
                        self.examples.push(format!("{}: {d}", r.ts_open_ns));
                    }
                }
            }
        }
        self.live_only += live.len() as u64;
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
        t.add(&rest, &live);
        assert_eq!(
            t,
            Tally {
                compared: 2,
                matched: 1,
                differed: 1,
                rest_only: 1,
                live_only: 1,
                examples: vec!["2: low 99.5/100, volume 290/300, trades 6/7".into()],
            }
        );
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
