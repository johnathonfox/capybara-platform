//! The scan's funnel, as pure functions.
//!
//! v1 scored the whole market, pulling ~80 days of whole-market bars to do it.
//! Here the funnel has two stages so the expensive part (per-symbol bars) is
//! bounded:
//!
//! 1. **Shortlist** from one session of whole-market bars: price floor,
//!    equity-symbol grammar, held names out; then every top mover plus the
//!    rest ranked by v1's *previous* heuristic, |change %| × √volume, up to
//!    `shortlist` symbols.
//! 2. **Rank** the shortlist with the full v1 screener on per-symbol bars
//!    (composite score + the top-mover bonus), after the 20-day volume floor.
//!
//! Spread, earnings and news filters then run on the ranked list in order
//! until `top_n` candidates survive (see `scan.rs`).

use std::collections::{BTreeMap, HashMap, HashSet};

use rust_decimal::{Decimal, MathematicalOps};
use rust_decimal_macros::dec;
use serde::Serialize;

use context_sources::{DailyBar, Movers};

use crate::config::ScanConfig;
use crate::filters;
use crate::screener::{self, SignalSet};
use contracts::idea_ops::drop_reason;

/// The scan's drops ledger. Its counts are what the scan posts (core-api
/// records them as the scan's `dropped`); behind them it keeps which symbol
/// dropped for which reason, in the order the funnel dropped it, so a run
/// can be explained symbol by symbol rather than only counted.
///
/// A degraded marker (`contracts::idea_ops::degraded`) is counted like a
/// drop but names no symbol: it is a source the scan failed open on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drops {
    counts: BTreeMap<String, i64>,
    trace: Vec<(String, &'static str)>,
}

impl Drops {
    pub fn new() -> Self {
        Self::default()
    }

    /// `symbol` left the funnel for `reason` (`contracts::idea_ops::drop_reason`).
    pub fn record_drop(&mut self, symbol: &str, reason: &'static str) {
        self.bump(reason);
        self.trace.push((symbol.to_string(), reason));
    }

    /// The scan carried on without a source (`contracts::idea_ops::degraded`).
    pub fn record_degraded(&mut self, marker: &'static str) {
        self.bump(marker);
    }

    fn bump(&mut self, key: &str) {
        *self.counts.entry(key.to_string()).or_default() += 1;
    }

    /// Counts by drop reason and degraded marker. A key is present only
    /// once counted.
    pub fn counts(&self) -> &BTreeMap<String, i64> {
        &self.counts
    }

    /// One key's count, 0 when never counted.
    pub fn count(&self, key: &str) -> i64 {
        self.counts.get(key).copied().unwrap_or(0)
    }

    /// Every symbol's drop, in the order recorded.
    pub fn trace(&self) -> &[(String, &'static str)] {
        &self.trace
    }

    /// The reasons `symbol` was dropped for, in the order recorded. Empty
    /// for a symbol the funnel never dropped (or never saw).
    pub fn explain(&self, symbol: &str) -> Vec<&'static str> {
        self.trace
            .iter()
            .filter(|(s, _)| s == symbol)
            .map(|(_, r)| *r)
            .collect()
    }

    /// The counts, for the wire (`CandidatesReq::dropped`).
    pub fn into_counts(self) -> BTreeMap<String, i64> {
        self.counts
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shortlisted {
    pub symbol: String,
    pub price: Decimal,
    /// Percent vs the previous session's close.
    pub change_pct: Decimal,
    pub volume: Decimal,
    pub is_top_mover: bool,
}

/// Percent change from `prev` to `now`, `None` without a positive base.
pub fn change_pct(now: Decimal, prev: Decimal) -> Option<Decimal> {
    (prev > Decimal::ZERO).then(|| (now - prev) / prev * dec!(100))
}

/// Stage 1. `today` and `prev` are whole-market bars for the scan session
/// and the session before it.
pub fn shortlist(
    today: &[DailyBar],
    prev: &[DailyBar],
    movers: Option<&Movers>,
    held: &HashSet<String>,
    cfg: &ScanConfig,
    drops: &mut Drops,
) -> Vec<Shortlisted> {
    let prev_close: HashMap<&str, Decimal> =
        prev.iter().map(|b| (b.symbol.as_str(), b.close)).collect();
    let mover_set: HashSet<&str> = movers
        .map(|m| {
            m.gainers
                .iter()
                .chain(&m.losers)
                .map(|r| r.symbol.as_str())
                .collect()
        })
        .unwrap_or_default();

    let mut rows: Vec<Shortlisted> = Vec::new();
    for b in today {
        let sym = b.symbol.as_str();
        if !contracts::registry::is_equity_symbol(sym) {
            drops.record_drop(sym, drop_reason::NOT_EQUITY_SYMBOL);
            continue;
        }
        if held.contains(sym) {
            drops.record_drop(sym, drop_reason::HELD);
            continue;
        }
        if let Err(r) = filters::price_floor(b.close, cfg.min_price) {
            drops.record_drop(sym, r);
            continue;
        }
        let Some(chg) = prev_close.get(sym).and_then(|p| change_pct(b.close, *p)) else {
            drops.record_drop(sym, drop_reason::NO_PREVIOUS_CLOSE);
            continue;
        };
        rows.push(Shortlisted {
            symbol: b.symbol.clone(),
            price: b.close,
            change_pct: chg,
            volume: b.volume,
            is_top_mover: mover_set.contains(sym),
        });
    }

    // Movers first (all of them), then by |change| × √volume. Ties break on
    // symbol so the shortlist is deterministic.
    let key = |r: &Shortlisted| r.change_pct.abs() * r.volume.sqrt().unwrap_or_default();
    rows.sort_by(|a, b| {
        b.is_top_mover
            .cmp(&a.is_top_mover)
            .then_with(|| key(b).cmp(&key(a)))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let movers_kept = rows.iter().filter(|r| r.is_top_mover).count();
    let keep = cfg.shortlist.max(movers_kept);
    for cut in rows.iter().skip(keep) {
        drops.record_drop(&cut.symbol, drop_reason::BELOW_SHORTLIST);
    }
    rows.truncate(keep);
    rows
}

#[derive(Debug, Clone, Serialize)]
pub struct Ranked {
    #[serde(flatten)]
    pub row: Shortlisted,
    pub signals: SignalSet,
    /// v1 composite score, before the mover bonus.
    pub composite: Decimal,
    /// What the list is sorted by: composite plus the mover bonus.
    pub rank_score: Decimal,
}

/// Stage 2. `bars` maps symbol → oldest-first daily bars; a symbol whose bars
/// could not be fetched is dropped as `bars_unavailable`.
pub fn rank(
    rows: Vec<Shortlisted>,
    bars: &HashMap<String, Vec<DailyBar>>,
    cfg: &ScanConfig,
    drops: &mut Drops,
) -> Vec<Ranked> {
    let mut out: Vec<Ranked> = rows
        .into_iter()
        .filter_map(|row| {
            let Some(b) = bars.get(&row.symbol) else {
                drops.record_drop(&row.symbol, drop_reason::BARS_UNAVAILABLE);
                return None;
            };
            if let Err(r) = filters::volume_floor(b, cfg.min_avg_volume_20d) {
                drops.record_drop(&row.symbol, r);
                return None;
            }
            let signals = screener::compute_signals(b);
            let composite = screener::composite_score(&signals, row.change_pct);
            let bonus = if row.is_top_mover {
                cfg.mover_bonus
            } else {
                Decimal::ZERO
            };
            Some(Ranked {
                rank_score: composite + bonus,
                composite,
                signals,
                row,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.rank_score
            .cmp(&a.rank_score)
            .then_with(|| a.row.symbol.cmp(&b.row.symbol))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveTime, Utc};
    use context_sources::{Mover, Vendor};
    use contracts::idea_ops::degraded;

    pub(crate) fn cfg() -> ScanConfig {
        ScanConfig {
            run_at_et: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
            top_n: 2,
            movers_top: 20,
            shortlist: 3,
            bars_lookback: 80,
            min_price: dec!(1),
            min_avg_volume_20d: dec!(500000),
            max_spread_bps: dec!(50),
            earnings_blackout_days: 2,
            earnings_lookahead_days: 14,
            news_days_back: 7,
            news_min_articles: 1,
            mover_bonus: dec!(1000),
            funnel: crate::config::Funnel::Movers,
            swing: crate::config::SwingConfig::defaults(),
        }
    }

    fn b(sym: &str, close: Decimal, vol: Decimal) -> DailyBar {
        DailyBar {
            symbol: sym.into(),
            session: NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            open: close,
            high: close,
            low: close,
            close,
            volume: vol,
            vwap: None,
            trades: None,
        }
    }

    fn movers(syms: &[&str]) -> Movers {
        Movers {
            gainers: syms
                .iter()
                .map(|s| Mover {
                    symbol: s.to_string(),
                    price: dec!(10),
                    change: dec!(1),
                    percent_change: dec!(10),
                })
                .collect(),
            losers: vec![],
            as_of: Utc::now(),
            vendor: Vendor::Alpaca,
        }
    }

    #[test]
    fn shortlist_filters_and_orders() {
        let today = vec![
            b("AAA", dec!(11), dec!(1000000)),  // +10%
            b("BBB", dec!(20), dec!(4000000)),  // +5%, more volume
            b("CCC", dec!(0.5), dec!(9000000)), // below the price floor
            b("DDD", dec!(10.1), dec!(100)),    // a mover, tiny move
            b("HELD", dec!(50), dec!(1)),       // held
            b("NEW", dec!(5), dec!(1)),         // no previous close
            b("EEE", dec!(30), dec!(100)),      // flat
            b("ABR-PD", dec!(25), dec!(1)),     // a preferred: not Alpaca equity grammar
        ];
        let prev = vec![
            b("AAA", dec!(10), dec!(1)),
            b("BBB", dec!(19.047619), dec!(1)),
            b("CCC", dec!(0.4), dec!(1)),
            b("DDD", dec!(10), dec!(1)),
            b("HELD", dec!(40), dec!(1)),
            b("EEE", dec!(30), dec!(1)),
        ];
        let held: HashSet<String> = ["HELD".to_string()].into();
        let mut drops = Drops::new();
        let s = shortlist(
            &today,
            &prev,
            Some(&movers(&["DDD"])),
            &held,
            &cfg(),
            &mut drops,
        );
        let syms: Vec<&str> = s.iter().map(|r| r.symbol.as_str()).collect();
        // DDD first (mover); then BBB (5% × √4e6 = 10000) over AAA (10% × 1000).
        assert_eq!(syms, ["DDD", "BBB", "AAA"]);
        assert_eq!(drops.count("price_below_floor"), 1);
        assert_eq!(drops.count("held"), 1);
        assert_eq!(drops.count("no_previous_close"), 1);
        assert_eq!(drops.count("below_shortlist"), 1);
        assert_eq!(drops.count("not_equity_symbol"), 1);
        assert_eq!(s[2].change_pct, dec!(10));
        // Each drop is the symbol's own, in the order the funnel met it.
        assert_eq!(
            drops.trace(),
            [
                ("CCC".to_string(), drop_reason::PRICE_BELOW_FLOOR),
                ("HELD".to_string(), drop_reason::HELD),
                ("NEW".to_string(), drop_reason::NO_PREVIOUS_CLOSE),
                ("ABR-PD".to_string(), drop_reason::NOT_EQUITY_SYMBOL),
                ("EEE".to_string(), drop_reason::BELOW_SHORTLIST),
            ]
        );
        assert_eq!(drops.explain("EEE"), [drop_reason::BELOW_SHORTLIST]);
        assert!(drops.explain("AAA").is_empty());
        assert_ledger_adds_up(&drops);
    }

    #[test]
    fn movers_are_never_cut_by_the_shortlist_size() {
        let today: Vec<DailyBar> = ["A", "B", "C", "D", "E"]
            .iter()
            .map(|s| b(s, dec!(11), dec!(1)))
            .collect();
        let prev: Vec<DailyBar> = today
            .iter()
            .map(|x| b(&x.symbol, dec!(10), dec!(1)))
            .collect();
        let s = shortlist(
            &today,
            &prev,
            Some(&movers(&["A", "B", "C", "D"])),
            &HashSet::new(),
            &cfg(),
            &mut Drops::new(),
        );
        assert_eq!(s.len(), 4);
        assert!(s.iter().all(|r| r.is_top_mover));
    }

    fn series(sym: &str, n: usize, vol: Decimal) -> Vec<DailyBar> {
        (0..n)
            .map(|i| {
                let px = dec!(10) + Decimal::from(i % 3);
                DailyBar {
                    symbol: sym.into(),
                    session: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
                        + chrono::Days::new(i as u64),
                    open: px,
                    high: px + dec!(0.5),
                    low: px - dec!(0.5),
                    close: px,
                    volume: vol,
                    vwap: None,
                    trades: None,
                }
            })
            .collect()
    }

    #[test]
    fn rank_applies_volume_floor_and_mover_bonus() {
        let row = |s: &str, chg: Decimal, mover: bool| Shortlisted {
            symbol: s.into(),
            price: dec!(10),
            change_pct: chg,
            volume: dec!(1),
            is_top_mover: mover,
        };
        let rows = vec![
            row("BIG", dec!(30), false),
            row("MOV", dec!(1), true),
            row("THIN", dec!(50), false),
            row("GONE", dec!(9), false),
        ];
        let bars: HashMap<String, Vec<DailyBar>> = [
            ("BIG".to_string(), series("BIG", 60, dec!(1000000))),
            ("MOV".to_string(), series("MOV", 60, dec!(1000000))),
            ("THIN".to_string(), series("THIN", 60, dec!(1000))),
        ]
        .into();
        let mut drops = Drops::new();
        let r = rank(rows, &bars, &cfg(), &mut drops);
        assert_eq!(
            r.iter().map(|x| x.row.symbol.as_str()).collect::<Vec<_>>(),
            ["MOV", "BIG"]
        );
        assert_eq!(r[0].rank_score - r[0].composite, dec!(1000));
        assert_eq!(drops.count("avg_volume_below_floor"), 1);
        assert_eq!(drops.count("bars_unavailable"), 1);
        assert_eq!(drops.explain("THIN"), [drop_reason::AVG_VOLUME_BELOW_FLOOR]);
        assert_eq!(drops.explain("GONE"), [drop_reason::BARS_UNAVAILABLE]);
        assert!(drops.explain("BIG").is_empty());
        assert_ledger_adds_up(&drops);
    }

    /// The counts are exactly the degraded markers plus the trace,
    /// aggregated by reason: nothing is counted that cannot be explained.
    fn assert_ledger_adds_up(drops: &Drops) {
        let mut from_trace: BTreeMap<String, i64> = BTreeMap::new();
        for (_, reason) in drops.trace() {
            *from_trace.entry(reason.to_string()).or_default() += 1;
        }
        for (key, n) in drops.counts() {
            if degraded::ALL.contains(&key.as_str()) {
                assert!(!from_trace.contains_key(key), "{key} named a symbol");
                from_trace.insert(key.clone(), *n);
            }
        }
        assert_eq!(&from_trace, drops.counts());
    }

    #[test]
    fn the_ledger_counts_markers_and_traces_symbols() {
        let mut drops = Drops::new();
        drops.record_degraded(degraded::MOVERS_UNAVAILABLE);
        drops.record_drop("AAA", drop_reason::HELD);
        drops.record_drop("BBB", drop_reason::BELOW_SHORTLIST);
        drops.record_drop("CCC", drop_reason::BELOW_SHORTLIST);
        drops.record_degraded(degraded::SNAPSHOTS_UNAVAILABLE);
        // One scan drops a symbol once; the ledger keeps any repeat in order.
        drops.record_drop("AAA", drop_reason::NO_RECENT_NEWS);
        assert_ledger_adds_up(&drops);

        assert_eq!(
            drops.explain("AAA"),
            [drop_reason::HELD, drop_reason::NO_RECENT_NEWS]
        );
        assert_eq!(drops.explain("CCC"), [drop_reason::BELOW_SHORTLIST]);
        assert!(drops.explain("ZZZ").is_empty());
        assert_eq!(drops.count(drop_reason::BELOW_SHORTLIST), 2);
        assert_eq!(drops.count(drop_reason::SPREAD_TOO_WIDE), 0);
        assert!(!drops.counts().contains_key(drop_reason::SPREAD_TOO_WIDE));

        let wire = drops.clone().into_counts();
        assert_eq!(&wire, drops.counts());
        assert_eq!(
            serde_json::to_string(&wire).unwrap(),
            r#"{"below_shortlist":2,"held":1,"movers_unavailable":1,"no_recent_news":1,"snapshots_unavailable":1}"#
        );
        assert_eq!(Drops::new().into_counts(), BTreeMap::new());
    }

    #[test]
    fn volume_floor_fails_closed_on_short_history() {
        assert_eq!(
            filters::volume_floor(&series("X", 4, dec!(9999999)), dec!(1)),
            Err("insufficient_history")
        );
        assert_eq!(
            filters::volume_floor(&series("X", 5, dec!(1)), dec!(1)),
            Ok(())
        );
    }
}
