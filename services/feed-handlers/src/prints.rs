//! The index's stocks' prints today (W8, operator 2026-12-03: "Collect and
//! show only"): every SIP trade in `FEED_PRINTS_SYMBOLS`, counted here and
//! never published to the bus. How much printed off-exchange (Alpaca's
//! exchange code `D`: FINRA's trade reporting facilities, where dark pools
//! and internalizers report), and the block prints (at least
//! `FEED_PRINTS_BLOCK_NOTIONAL_USD`, $1,000,000).
//!
//! The trades come through the shared decoder (`marketdata::alpaca`), so
//! prices and sizes are decimals from the wire. A print has no side: these
//! counts say something is unusual, never which way. Counts reset on each New
//! York date; a restart mid-day counts from then (the report says since
//! when). Display only: no model, score or alert reads them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use axum::{extract::State, routing::get, Json, Router};
use contracts::proto::market::Trade;
use contracts::watch::{BlockPrint, PrintStats, PrintsReport};
use rust_decimal::Decimal;
use std::str::FromStr;

/// Alpaca's exchange code for FINRA's trade reporting facilities.
pub const OFF_EXCHANGE: &str = "D";
/// How many of a symbol's largest blocks are kept.
const LARGEST: usize = 3;

#[derive(Debug, Default)]
struct Day {
    day: Option<i32>,
    since_ns: Option<i64>,
    stats: BTreeMap<String, PrintStats>,
}

#[derive(Debug)]
pub struct PrintBook {
    symbols: BTreeSet<String>,
    block_notional: Decimal,
    day: Mutex<Day>,
}

impl PrintBook {
    pub fn new(symbols: BTreeSet<String>, block_notional: Decimal) -> Arc<Self> {
        Arc::new(Self {
            symbols,
            block_notional,
            day: Mutex::new(Day::default()),
        })
    }

    pub fn symbols(&self) -> &BTreeSet<String> {
        &self.symbols
    }

    /// The venue symbol of `trade` if it is one this book counts.
    pub fn watched(&self, trade: &Trade) -> Option<String> {
        let sym = trade
            .instrument_id
            .strip_suffix(".US")
            .unwrap_or(&trade.instrument_id);
        self.symbols.contains(sym).then(|| sym.to_string())
    }

    /// Count one decoded trade (`symbol` from [`PrintBook::watched`]). A
    /// trade from a later trading date starts a new day; one from an earlier
    /// date (a late print) is not counted. The trading date, not the
    /// calendar one: from 2026-12-06 the SIP carries the night session
    /// (21:00–04:00 ET), whose prints belong to the next session
    /// ([`common::session::us_trade_date`]).
    pub fn observe(&self, symbol: &str, trade: &Trade) {
        let (Ok(price), Ok(size)) = (
            Decimal::from_str(&trade.price),
            Decimal::from_str(&trade.size),
        ) else {
            return;
        };
        let Some(date) = common::session::us_trade_date(trade.ts_event_ns) else {
            return;
        };
        let mut d = self.day.lock().unwrap_or_else(|p| p.into_inner());
        match d.day {
            Some(cur) if date < cur => return,
            Some(cur) if date == cur => {}
            _ => {
                *d = Day {
                    day: Some(date),
                    since_ns: Some(trade.ts_event_ns),
                    stats: BTreeMap::new(),
                };
            }
        }
        let off = trade.exchange == OFF_EXCHANGE;
        let notional = price * size;
        let s = d
            .stats
            .entry(symbol.to_string())
            .or_insert_with(|| PrintStats {
                symbol: symbol.to_string(),
                trades: 0,
                volume: Decimal::ZERO,
                off_exchange_trades: 0,
                off_exchange_volume: Decimal::ZERO,
                blocks: 0,
                block_notional: Decimal::ZERO,
                off_exchange_blocks: 0,
                largest_blocks: Vec::new(),
            });
        s.trades += 1;
        s.volume += size;
        if off {
            s.off_exchange_trades += 1;
            s.off_exchange_volume += size;
        }
        if notional >= self.block_notional {
            s.blocks += 1;
            s.block_notional += notional;
            if off {
                s.off_exchange_blocks += 1;
            }
            let b = BlockPrint {
                at_ns: trade.ts_event_ns,
                price,
                size,
                exchange: trade.exchange.clone(),
            };
            s.largest_blocks.push(b);
            s.largest_blocks
                .sort_by_key(|b| std::cmp::Reverse(b.price * b.size));
            s.largest_blocks.truncate(LARGEST);
        }
    }

    pub fn report(&self, now_ns: i64) -> PrintsReport {
        let d = self.day.lock().unwrap_or_else(|p| p.into_inner());
        PrintsReport {
            generated_at_ns: now_ns,
            day: d
                .day
                .and_then(chrono::NaiveDate::from_num_days_from_ce_opt)
                .map(|x| x.to_string()),
            counting_since_ns: d.since_ns,
            block_notional_usd: self.block_notional,
            symbols: d.stats.values().cloned().collect(),
        }
    }
}

pub fn router(book: Arc<PrintBook>) -> Router {
    Router::new().route("/prints", get(prints)).with_state(book)
}

async fn prints(State(book): State<Arc<PrintBook>>) -> Json<PrintsReport> {
    Json(book.report(common::time::now_unix_ns()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-03 15:00 UTC is 10:00 ET.
    const T0: i64 = 1_796_310_000_000_000_000;

    fn trade(sym: &str, x: &str, price: &str, size: &str, ts: i64) -> Trade {
        Trade {
            instrument_id: format!("{sym}.US"),
            price: price.into(),
            size: size.into(),
            exchange: x.into(),
            ts_event_ns: ts,
            ..Default::default()
        }
    }

    fn book() -> Arc<PrintBook> {
        PrintBook::new(
            ["NVDA".to_string(), "AMD".to_string()].into(),
            Decimal::from(1_000_000),
        )
    }

    fn count(b: &PrintBook, t: &Trade) {
        if let Some(s) = b.watched(t) {
            b.observe(&s, t);
        }
    }

    #[test]
    fn off_exchange_and_blocks_are_counted_per_symbol() {
        let b = book();
        count(&b, &trade("NVDA", "V", "150", "100", T0));
        count(&b, &trade("NVDA", "D", "150", "300", T0 + 1));
        // $1.5M off-exchange: a block.
        count(&b, &trade("NVDA", "D", "150", "10000", T0 + 2));
        // $1.2M on an exchange: a block too.
        count(&b, &trade("NVDA", "Q", "150", "8000", T0 + 3));
        count(&b, &trade("SOXL", "D", "40", "1", T0)); // not watched
        let r = b.report(T0 + 10);
        assert_eq!(r.day.as_deref(), Some("2026-12-03"));
        assert_eq!(r.counting_since_ns, Some(T0));
        assert_eq!(r.symbols.len(), 1);
        let n = &r.symbols[0];
        assert_eq!((n.trades, n.off_exchange_trades), (4, 2));
        assert_eq!(n.volume, Decimal::from(18_400));
        assert_eq!(n.off_exchange_volume, Decimal::from(10_300));
        assert_eq!((n.blocks, n.off_exchange_blocks), (2, 1));
        assert_eq!(n.block_notional, Decimal::from(2_700_000));
        assert_eq!(n.largest_blocks[0].exchange, "D", "largest first");
        assert_eq!(n.largest_blocks.len(), 2);
    }

    #[test]
    fn a_new_new_york_day_starts_over_and_a_late_print_is_not_counted() {
        let b = book();
        count(&b, &trade("AMD", "D", "200", "10", T0));
        let next_day = T0 + 24 * 3_600_000_000_000;
        count(&b, &trade("AMD", "V", "200", "5", next_day));
        count(&b, &trade("AMD", "D", "200", "99", T0 + 5)); // yesterday's, late
        let r = b.report(next_day);
        assert_eq!(r.day.as_deref(), Some("2026-12-04"));
        assert_eq!(r.symbols[0].volume, Decimal::from(5));
        assert_eq!(r.symbols[0].off_exchange_volume, Decimal::ZERO);
    }

    #[test]
    fn a_night_session_print_counts_toward_the_next_session() {
        let ns = |s: &str| {
            s.parse::<chrono::DateTime<chrono::Utc>>()
                .unwrap()
                .timestamp_nanos_opt()
                .unwrap()
        };
        let b = book();
        // Thursday 2026-12-03 15:00 ET, then 22:00 ET (the night session).
        count(
            &b,
            &trade("AMD", "D", "200", "10", ns("2026-12-03T20:00:00Z")),
        );
        count(
            &b,
            &trade("AMD", "V", "200", "5", ns("2026-12-04T03:00:00Z")),
        );
        let r = b.report(ns("2026-12-04T03:00:01Z"));
        assert_eq!(r.day.as_deref(), Some("2026-12-04"), "Friday's session");
        assert_eq!(r.symbols[0].volume, Decimal::from(5));
        // Sunday 21:30 ET is Monday's.
        count(
            &b,
            &trade("AMD", "V", "200", "7", ns("2026-12-07T02:30:00Z")),
        );
        let r = b.report(ns("2026-12-07T02:30:01Z"));
        assert_eq!(r.day.as_deref(), Some("2026-12-07"));
    }

    #[test]
    fn the_largest_three_blocks_are_kept() {
        let b = book();
        for (i, sz) in ["7000", "9000", "8000", "10000"].iter().enumerate() {
            count(&b, &trade("NVDA", "D", "150", sz, T0 + i as i64));
        }
        let r = b.report(T0);
        let sizes: Vec<String> = r.symbols[0]
            .largest_blocks
            .iter()
            .map(|x| x.size.to_string())
            .collect();
        assert_eq!(sizes, vec!["10000", "9000", "8000"]);
    }
}
