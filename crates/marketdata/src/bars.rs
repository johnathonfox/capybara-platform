//! Trade → 1-minute bar aggregation. Deterministic by construction: OHLCV is
//! exact `rust_decimal` arithmetic (never float) and emission order is stable,
//! so replaying a recorded day yields byte-identical candles (the Phase 1
//! milestone). The pure fold lives here; the consuming service owns the bus.
//!
//! A bar covers `[bucket, bucket + 1min)` keyed on `ts_event_ns` (the exchange
//! clock). Trades are assumed in-order per instrument — Alpaca's tape is — so a
//! trade older than its instrument's open bar is a `LateTrade` the caller counts
//! and drops rather than silently mis-bucketing.
//!
//! A minute is emitted at most once per instrument. The aggregator remembers
//! the last bucket it emitted, so a trade for that minute or an earlier one —
//! late after a wall-clock flush, or replayed after a restart — is refused as
//! `AlreadyEmitted` instead of opening a second, partial bar with the same
//! `ts_open_ns` (#88).
//!
//! **Which prints move which fields** (BACKLOG `F-25`) follows Alpaca's own
//! minute-bar rules (`crate::eligibility`), so a live-built SIP bar is the bar
//! Alpaca's REST history returns: an odd lot, an average-price or an
//! out-of-sequence print adds volume and moves no price, and an official open
//! or close adds nothing. A minute whose prints set no price, or no volume,
//! has no bar, as at Alpaca. A crypto print carries no conditions and moves
//! every field.
//!
//! **A print delivered twice is folded once.** Two feed-handlers pods during a
//! rolling deploy produce the same prints; each open bar remembers the
//! `(exchange, seq)` of every identified print it folded and refuses a repeat
//! as `Duplicate`. `seq` 0 means the vendor sent no id, and is never deduped.

use std::collections::{HashMap, HashSet};

use rust_decimal::Decimal;
use thiserror::Error;

use contracts::proto::market::{Bar, Trade};

use crate::decimal::{parse_decimal, MoneyError};
use crate::eligibility::{self, BarEligibility};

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
    #[error("trade for {instrument}: bucket {bucket} was already emitted (through {emitted})")]
    AlreadyEmitted {
        instrument: String,
        bucket: i64,
        emitted: i64,
    },
    /// The same print (`exchange`, `seq`) was already folded into this bar.
    #[error(
        "duplicate trade for {instrument}: {exchange}/{seq} already folded into bucket {bucket}"
    )]
    Duplicate {
        instrument: String,
        bucket: i64,
        exchange: String,
        seq: u64,
    },
}

/// The in-progress bar for a single instrument. Prices are unset until a
/// print that may move them arrives (`F-25`).
struct OpenBar {
    bucket_ns: i64,
    open: Option<Decimal>,
    high: Option<Decimal>,
    low: Option<Decimal>,
    close: Option<Decimal>,
    volume: Decimal,
    trade_count: u64,
    source: i32,
    /// `(exchange, seq)` of every identified print folded into this bar.
    seen: HashSet<(String, u64)>,
}

impl OpenBar {
    fn new(bucket_ns: i64, source: i32) -> Self {
        Self {
            bucket_ns,
            open: None,
            high: None,
            low: None,
            close: None,
            volume: Decimal::ZERO,
            trade_count: 0,
            source,
            seen: HashSet::new(),
        }
    }

    /// Whether this print was already folded. Records it if not.
    fn repeat(&mut self, trade: &Trade) -> bool {
        trade.seq != 0 && !self.seen.insert((trade.exchange.clone(), trade.seq))
    }

    fn fold(&mut self, price: Decimal, size: Decimal, rule: BarEligibility) {
        if rule.price {
            self.open.get_or_insert(price);
            self.high = Some(self.high.map_or(price, |h| h.max(price)));
            self.low = Some(self.low.map_or(price, |l| l.min(price)));
            self.close = Some(price);
        }
        if rule.volume {
            self.volume += size;
            self.trade_count += 1;
        }
    }

    /// The bar, if Alpaca would emit one: none of open, high, low, close and
    /// volume is zero (unset).
    fn into_bar(self, instrument_id: String) -> Option<Bar> {
        let (Some(open), Some(high), Some(low), Some(close)) =
            (self.open, self.high, self.low, self.close)
        else {
            return None;
        };
        if self.volume.is_zero() {
            return None;
        }
        Some(Bar {
            instrument_id,
            span: SPAN_1M.to_string(),
            ts_open_ns: self.bucket_ns,
            open: open.to_string(),
            high: high.to_string(),
            low: low.to_string(),
            close: close.to_string(),
            volume: self.volume.to_string(),
            trade_count: self.trade_count,
            source: self.source,
        })
    }
}

/// Folds a stream of trades into 1-minute bars, one open bar per instrument.
pub struct Aggregator {
    open: HashMap<String, OpenBar>,
    /// The newest bucket emitted per instrument. Survives a flush, which is
    /// the point: a flushed minute must not be reopened by a late trade.
    emitted: HashMap<String, i64>,
}

impl Aggregator {
    pub fn new() -> Self {
        Self {
            open: HashMap::new(),
            emitted: HashMap::new(),
        }
    }

    /// Record that `instrument_id`'s bars through `bucket_ns` were already
    /// emitted — by a previous process, recovered from a checkpoint. Never
    /// moves a watermark backwards.
    pub fn seed_emitted(&mut self, instrument_id: &str, bucket_ns: i64) {
        let mark = self
            .emitted
            .entry(instrument_id.to_string())
            .or_insert(bucket_ns);
        *mark = (*mark).max(bucket_ns);
    }

    /// The newest emitted bucket per instrument.
    pub fn emitted(&self) -> impl Iterator<Item = (&str, i64)> {
        self.emitted.iter().map(|(id, b)| (id.as_str(), *b))
    }

    /// The bucket of `instrument_id`'s open bar, if one is open.
    pub fn open_bucket(&self, instrument_id: &str) -> Option<i64> {
        self.open.get(instrument_id).map(|bar| bar.bucket_ns)
    }

    /// Fold `trade` into its instrument's bar. Returns the just-completed bar
    /// when this trade advances the instrument into a new minute and that
    /// minute has a bar; otherwise `None`. A trade older than the open bucket
    /// is a `LateTrade` error, a print already folded is a `Duplicate`.
    pub fn observe(&mut self, trade: &Trade) -> Result<Option<Bar>, AggError> {
        let price = parse_decimal(&trade.price)?;
        let size = parse_decimal(&trade.size)?;
        let bucket = bucket_start(trade.ts_event_ns);
        let rule = eligibility::minute_bar(&trade.conditions, &trade.tape);

        let Some(bar) = self.open.get_mut(&trade.instrument_id) else {
            if let Some(&emitted) = self.emitted.get(&trade.instrument_id) {
                if bucket <= emitted {
                    return Err(AggError::AlreadyEmitted {
                        instrument: trade.instrument_id.clone(),
                        bucket,
                        emitted,
                    });
                }
            }
            let mut bar = OpenBar::new(bucket, trade.source);
            bar.repeat(trade);
            bar.fold(price, size, rule);
            self.open.insert(trade.instrument_id.clone(), bar);
            return Ok(None);
        };

        if bucket == bar.bucket_ns {
            if bar.repeat(trade) {
                return Err(AggError::Duplicate {
                    instrument: trade.instrument_id.clone(),
                    bucket,
                    exchange: trade.exchange.clone(),
                    seq: trade.seq,
                });
            }
            bar.fold(price, size, rule);
            Ok(None)
        } else if bucket > bar.bucket_ns {
            let mut next = OpenBar::new(bucket, trade.source);
            next.repeat(trade);
            next.fold(price, size, rule);
            let completed = std::mem::replace(bar, next);
            self.emitted
                .insert(trade.instrument_id.clone(), completed.bucket_ns);
            Ok(completed.into_bar(trade.instrument_id.clone()))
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
        self.flush_elapsed_where(now_ns, |_| true)
    }

    /// [`flush_elapsed`](Self::flush_elapsed), restricted to instruments for
    /// which `may_close` holds — a caller that is still reading an
    /// instrument's backlog must not close its minute by wall clock before
    /// the minute's remaining trades are read.
    pub fn flush_elapsed_where(
        &mut self,
        now_ns: i64,
        may_close: impl Fn(&str) -> bool,
    ) -> Vec<Bar> {
        let ready: Vec<String> = self
            .open
            .iter()
            .filter(|(id, bar)| bar.bucket_ns + MINUTE_NS <= now_ns && may_close(id))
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
    /// order so batched emissions are deterministic. A closed minute with no
    /// bar (`F-25`) is still recorded as emitted: it must not reopen.
    fn take(&mut self, ids: Vec<String>) -> Vec<Bar> {
        let mut bars: Vec<Bar> = ids
            .into_iter()
            .filter_map(|id| {
                let bar = self.open.remove(&id)?;
                self.emitted.insert(id.clone(), bar.bucket_ns);
                bar.into_bar(id)
            })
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
            exchange: String::new(),
            conditions: Vec::new(),
            tape: String::new(),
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
    fn late_trade_after_a_flush_does_not_reopen_the_minute() {
        // #88: the 10s wall-clock flush closed MIN1; a straggler for MIN1 used
        // to open a second bar with the same ts_open_ns.
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap();
        assert_eq!(agg.flush_elapsed(MIN2).len(), 1);
        let err = agg
            .observe(&trade("AAPL.US", MIN1 + 59_000_000_000, "101", "1"))
            .unwrap_err();
        assert!(
            matches!(err, AggError::AlreadyEmitted { bucket, emitted, .. } if bucket == MIN1 && emitted == MIN1)
        );
        assert!(agg.drain().is_empty());
        // The next minute still opens normally.
        agg.observe(&trade("AAPL.US", MIN2, "102", "1")).unwrap();
        assert_eq!(agg.open_bucket("AAPL.US"), Some(MIN2));
    }

    #[test]
    fn seeded_watermark_refuses_replayed_minutes_only() {
        let mut agg = Aggregator::new();
        agg.seed_emitted("AAPL.US", MIN1);
        agg.seed_emitted("AAPL.US", MIN1 - 60_000_000_000); // never backwards
        assert!(matches!(
            agg.observe(&trade("AAPL.US", MIN1 + 5, "100", "1")),
            Err(AggError::AlreadyEmitted { .. })
        ));
        assert_eq!(
            agg.observe(&trade("AAPL.US", MIN2, "100", "1")).unwrap(),
            None
        );
        // Another instrument is unaffected.
        assert_eq!(
            agg.observe(&trade("MSFT.US", MIN1, "1", "1")).unwrap(),
            None
        );
        let emitted: HashMap<&str, i64> = agg.emitted().collect();
        assert_eq!(emitted.get("AAPL.US"), Some(&MIN1));
    }

    #[test]
    fn advancing_records_the_emitted_watermark() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap();
        assert!(agg
            .observe(&trade("AAPL.US", MIN2, "101", "1"))
            .unwrap()
            .is_some());
        assert_eq!(agg.emitted().collect::<Vec<_>>(), vec![("AAPL.US", MIN1)]);
    }

    #[test]
    fn flush_elapsed_where_holds_back_refused_instruments() {
        let mut agg = Aggregator::new();
        agg.observe(&trade("AAPL.US", MIN1, "100", "1")).unwrap();
        agg.observe(&trade("MSFT.US", MIN1, "200", "1")).unwrap();
        let bars = agg.flush_elapsed_where(MIN2, |id| id == "MSFT.US");
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].instrument_id, "MSFT.US");
        assert_eq!(agg.open_bucket("AAPL.US"), Some(MIN1));
    }

    fn print(ts_ns: i64, px: &str, sz: &str, seq: u64, conds: &[&str]) -> Trade {
        Trade {
            seq,
            exchange: "V".into(),
            conditions: conds.iter().map(|c| c.to_string()).collect(),
            tape: "C".into(),
            ..trade("AAPL.US", ts_ns, px, sz)
        }
    }

    /// `F-25`: an odd lot and an out-of-sequence print add volume and move no
    /// price; an official close adds nothing; regular sales set every field.
    #[test]
    fn ineligible_prints_move_only_what_alpaca_lets_them() {
        let mut agg = Aggregator::new();
        for t in [
            print(MIN1, "90", "5", 1, &["@", "I"]), // odd lot: volume only
            print(MIN1 + 1, "100", "100", 2, &["@"]), // opens
            print(MIN1 + 2, "130", "200", 3, &["@", "Z"]), // out of sequence
            print(MIN1 + 3, "101", "100", 4, &["@", "F"]), // sweep: closes
            print(MIN1 + 4, "50", "9999", 5, &["M"]), // official close: nothing
            print(MIN1 + 5, "99", "300", 6, &["B"]), // tape C: bunched, all
            print(MIN1 + 6, "70", "10", 7, &["@", "4"]), // derivatively priced
        ] {
            assert_eq!(agg.observe(&t).unwrap(), None);
        }
        let bar = &agg.drain()[0];
        assert_eq!(
            (&*bar.open, &*bar.high, &*bar.low, &*bar.close),
            ("100", "101", "99", "99")
        );
        assert_eq!(bar.volume, "715"); // 5 + 100 + 200 + 100 + 300 + 10
        assert_eq!(bar.trade_count, 6);
    }

    /// A minute of prints that set no price has no bar, as at Alpaca, and
    /// stays closed: a late print for it is refused like any emitted minute.
    #[test]
    fn a_minute_with_no_price_setting_print_has_no_bar() {
        let mut agg = Aggregator::new();
        agg.observe(&print(MIN1, "100", "5", 1, &["@", "I"]))
            .unwrap();
        agg.observe(&print(MIN1 + 1, "100", "0", 2, &["Q"]))
            .unwrap();
        // Advancing closes MIN1 without a bar.
        assert_eq!(
            agg.observe(&print(MIN2, "101", "100", 3, &["@"])).unwrap(),
            None
        );
        // By wall clock: MIN3 holds only an odd lot, so the flush closes it
        // with no bar, and it stays closed.
        let min3 = MIN2 + 60_000_000_000;
        let emitted = agg
            .observe(&print(min3, "1", "1", 5, &["@", "I"]))
            .unwrap()
            .unwrap();
        assert_eq!(emitted.ts_open_ns, MIN2);
        assert!(agg.flush_elapsed(min3 + 60_000_000_000).is_empty());
        assert_eq!(agg.open_bucket("AAPL.US"), None);
        assert!(matches!(
            agg.observe(&print(min3 + 5, "100", "100", 6, &["@"])),
            Err(AggError::AlreadyEmitted { bucket, .. }) if bucket == min3
        ));
    }

    /// `F-25`: two feed-handlers pods during a rolling deploy deliver every
    /// print twice. Each is folded once; a print with no id is never deduped.
    #[test]
    fn a_print_delivered_twice_is_folded_once() {
        let mut agg = Aggregator::new();
        let a = print(MIN1, "100", "10", 7, &["@"]);
        let b = print(MIN1 + 1, "101", "20", 8, &["@"]);
        agg.observe(&a).unwrap();
        agg.observe(&b).unwrap();
        assert!(matches!(
            agg.observe(&a),
            Err(AggError::Duplicate { seq: 7, .. })
        ));
        assert!(matches!(
            agg.observe(&b),
            Err(AggError::Duplicate { seq: 8, .. })
        ));
        // The same id on another exchange is another print.
        let other = Trade {
            exchange: "N".into(),
            ..print(MIN1 + 2, "102", "30", 7, &["@"])
        };
        agg.observe(&other).unwrap();
        // No id: two identical crypto-style prints both count.
        let anon = print(MIN1 + 3, "103", "1", 0, &[]);
        agg.observe(&anon).unwrap();
        agg.observe(&anon).unwrap();
        let bar = &agg.drain()[0];
        assert_eq!(bar.volume, "62");
        assert_eq!(bar.trade_count, 5);
        assert_eq!(bar.close, "103");
    }

    /// The opening print of a minute is remembered too, so its repeat is
    /// refused even when it is the bar's first.
    #[test]
    fn the_first_print_of_a_minute_is_deduped() {
        let mut agg = Aggregator::new();
        agg.observe(&print(MIN1, "100", "1", 1, &["@"])).unwrap();
        let first = print(MIN2, "101", "10", 2, &["@"]);
        assert!(agg.observe(&first).unwrap().is_some());
        assert!(matches!(
            agg.observe(&first),
            Err(AggError::Duplicate { .. })
        ));
        assert_eq!(agg.drain()[0].volume, "10");
    }

    #[test]
    fn unparseable_amount_errors() {
        let mut agg = Aggregator::new();
        assert!(agg
            .observe(&trade("AAPL.US", MIN1, "not-money", "1"))
            .is_err());
    }
}
