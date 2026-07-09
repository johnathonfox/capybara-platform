//! Trade → 1-minute bar aggregation. Deterministic by construction: OHLCV is
//! exact `rust_decimal` arithmetic (never float) and emission order is stable,
//! so replaying a recorded day yields byte-identical candles (the Phase 1
//! milestone). The pure fold lives here; the consuming service owns the bus.
//!
//! A bar covers `[bucket, bucket + 1min)` keyed on `ts_event_ns` (the exchange
//! clock). Trades are assumed in-order per instrument — Alpaca's tape is — so a
//! trade older than its instrument's open bar is a `LateTrade` the caller counts
//! and drops rather than silently mis-bucketing.

use std::collections::HashMap;

use rust_decimal::Decimal;
use thiserror::Error;

use contracts::proto::market::{Bar, Trade};

use crate::decimal::{parse_decimal, MoneyError};

/// One minute in nanoseconds — the only span aggregated in phase 1.
const MINUTE_NS: i64 = 60_000_000_000;
const SPAN_1M: &str = "1m";

/// Floor a nanosecond timestamp to its minute-bucket start.
fn bucket_start(ts_event_ns: i64) -> i64 {
    ts_event_ns.div_euclid(MINUTE_NS) * MINUTE_NS
}

/// A trade could not be folded into a bar.
#[derive(Debug, Error)]
pub enum AggError {
    #[error("trade amount: {0}")]
    Amount(#[from] MoneyError),
    #[error("late trade for {instrument}: bucket {bucket} precedes open bucket {open}")]
    LateTrade {
        instrument: String,
        bucket: i64,
        open: i64,
    },
}

/// The in-progress bar for a single instrument.
struct OpenBar {
    bucket_ns: i64,
    open: Decimal,
    high: Decimal,
    low: Decimal,
    close: Decimal,
    volume: Decimal,
    trade_count: u64,
    source: i32,
}

impl OpenBar {
    fn start(bucket_ns: i64, price: Decimal, size: Decimal, source: i32) -> Self {
        Self {
            bucket_ns,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: size,
            trade_count: 1,
            source,
        }
    }

    fn fold(&mut self, price: Decimal, size: Decimal) {
        self.high = self.high.max(price);
        self.low = self.low.min(price);
        self.close = price;
        self.volume += size;
        self.trade_count += 1;
    }

    fn into_bar(self, instrument_id: String) -> Bar {
        Bar {
            instrument_id,
            span: SPAN_1M.to_string(),
            ts_open_ns: self.bucket_ns,
            open: self.open.to_string(),
            high: self.high.to_string(),
            low: self.low.to_string(),
            close: self.close.to_string(),
            volume: self.volume.to_string(),
            trade_count: self.trade_count,
            source: self.source,
        }
    }
}

/// Folds a stream of trades into 1-minute bars, one open bar per instrument.
pub struct Aggregator {
    open: HashMap<String, OpenBar>,
}

impl Aggregator {
    pub fn new() -> Self {
        Self {
            open: HashMap::new(),
        }
    }

    /// Fold `trade` into its instrument's bar. Returns the just-completed bar
    /// when this trade advances the instrument into a new minute; otherwise
    /// `None`. A trade older than the open bucket is a `LateTrade` error.
    pub fn observe(&mut self, trade: &Trade) -> Result<Option<Bar>, AggError> {
        let price = parse_decimal(&trade.price)?;
        let size = parse_decimal(&trade.size)?;
        let bucket = bucket_start(trade.ts_event_ns);

        let Some(bar) = self.open.get_mut(&trade.instrument_id) else {
            self.open.insert(
                trade.instrument_id.clone(),
                OpenBar::start(bucket, price, size, trade.source),
            );
            return Ok(None);
        };

        if bucket == bar.bucket_ns {
            bar.fold(price, size);
            Ok(None)
        } else if bucket > bar.bucket_ns {
            let completed =
                std::mem::replace(bar, OpenBar::start(bucket, price, size, trade.source));
            Ok(Some(completed.into_bar(trade.instrument_id.clone())))
        } else {
            Err(AggError::LateTrade {
                instrument: trade.instrument_id.clone(),
                bucket,
                open: bar.bucket_ns,
            })
        }
    }

    /// Emit and remove every open bar whose minute has fully elapsed by
    /// `now_ns`. Drives bar closure on the live path when a quiet instrument
    /// sees no advancing trade.
    pub fn flush_elapsed(&mut self, now_ns: i64) -> Vec<Bar> {
        let ready: Vec<String> = self
            .open
            .iter()
            .filter(|(_, bar)| bar.bucket_ns + MINUTE_NS <= now_ns)
            .map(|(id, _)| id.clone())
            .collect();
        self.take(ready)
    }

    /// Emit and remove all open bars (end of stream / shutdown).
    pub fn drain(&mut self) -> Vec<Bar> {
        let ids: Vec<String> = self.open.keys().cloned().collect();
        self.take(ids)
    }

    /// Remove `ids` and return their bars in a stable (ts_open, instrument)
    /// order so batched emissions are deterministic.
    fn take(&mut self, ids: Vec<String>) -> Vec<Bar> {
        let mut bars: Vec<Bar> = ids
            .into_iter()
            .filter_map(|id| self.open.remove(&id).map(|bar| bar.into_bar(id)))
            .collect();
        bars.sort_by(|a, b| {
            (a.ts_open_ns, &a.instrument_id).cmp(&(b.ts_open_ns, &b.instrument_id))
        });
        bars
    }
}

impl Default for Aggregator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::Source;

    const MIN1: i64 = 1_704_187_800_000_000_000; // 2024-01-02T09:30:00Z, minute-aligned
    const MIN2: i64 = 1_704_187_860_000_000_000; // +60s

    fn trade(instrument: &str, ts_ns: i64, price: &str, size: &str) -> Trade {
        Trade {
            instrument_id: instrument.into(),
            source: Source::AlpacaSip as i32,
            ts_event_ns: ts_ns,
            ts_recv_ns: ts_ns,
            price: price.into(),
            size: size.into(),
            seq: 0,
        }
    }

    #[test]
    fn folds_ohlcv_within_a_minute() {
        let mut agg = Aggregator::new();
        for (offset, px, sz) in [
            (0, "100", "1"),
            (10, "102", "2"),
            (20, "99", "3"),
            (30, "101", "4"),
        ] {
            assert_eq!(
                agg.observe(&trade("AAPL.US", MIN1 + offset, px, sz))
                    .unwrap(),
                None
            );
        }
        let bars = agg.drain();
        assert_eq!(bars.len(), 1);
        let bar = &bars[0];
        assert_eq!(bar.span, "1m");
        assert_eq!(bar.ts_open_ns, MIN1);
        assert_eq!(bar.open, "100");
        assert_eq!(bar.high, "102");
        assert_eq!(bar.low, "99");
        assert_eq!(bar.close, "101");
        assert_eq!(bar.volume, "10");
        assert_eq!(bar.trade_count, 4);
        assert_eq!(bar.source, Source::AlpacaSip as i32);
    }

    #[test]
    fn advancing_a_minute_emits_the_completed_bar() {
        let mut agg = Aggregator::new();
        assert_eq!(
            agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap(),
            None
        );
        assert_eq!(
            agg.observe(&trade("AAPL.US", MIN1 + 30, "105", "1"))
                .unwrap(),
            None
        );
        // A trade in the next minute closes the first bar.
        let emitted = agg
            .observe(&trade("AAPL.US", MIN2, "106", "1"))
            .unwrap()
            .unwrap();
        assert_eq!(emitted.ts_open_ns, MIN1);
        assert_eq!(emitted.open, "100");
        assert_eq!(emitted.close, "105");
        // The second minute's bar is still open until drained.
        let rest = agg.drain();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].ts_open_ns, MIN2);
        assert_eq!(rest[0].open, "106");
    }

    #[test]
    fn fractional_crypto_volume_sums_exactly() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("BTC-USD.X", MIN1, "42000.50", "0.001"))
            .unwrap();
        agg.observe(&trade("BTC-USD.X", MIN1 + 5, "42001.25", "0.002"))
            .unwrap();
        let bar = &agg.drain()[0];
        assert_eq!(bar.volume, "0.003");
        assert_eq!(bar.high, "42001.25");
        assert_eq!(bar.low, "42000.50");
    }

    #[test]
    fn instruments_aggregate_independently() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap();
        agg.observe(&trade("SPY.US", MIN1, "470", "1")).unwrap();
        let bars = agg.drain();
        assert_eq!(bars.len(), 2);
        // Stable order: same ts_open, sorted by instrument id.
        assert_eq!(bars[0].instrument_id, "AAPL.US");
        assert_eq!(bars[1].instrument_id, "SPY.US");
    }

    #[test]
    fn late_trade_is_rejected() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN2, "100", "1")).unwrap();
        let err = agg.observe(&trade("AAPL.US", MIN1, "99", "1")).unwrap_err();
        assert!(matches!(err, AggError::LateTrade { .. }));
    }

    #[test]
    fn flush_elapsed_closes_only_fully_elapsed_minutes() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap();
        // Still inside the minute → nothing flushes.
        assert!(agg.flush_elapsed(MIN1 + 30).is_empty());
        // Minute has fully elapsed → the bar closes.
        let bars = agg.flush_elapsed(MIN2);
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].ts_open_ns, MIN1);
        // And it's gone afterward.
        assert!(agg.drain().is_empty());
    }

    #[test]
    fn unparseable_amount_errors() {
        let mut agg = Aggregator::new();
        assert!(agg
            .observe(&trade("AAPL.US", MIN1, "not-money", "1"))
            .is_err());
    }
}
