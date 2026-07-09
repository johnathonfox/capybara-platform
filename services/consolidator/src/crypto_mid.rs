//! The crypto global-mid task: consume `md.quotes.v1`, track the latest quote
//! per venue per instrument, and on every `CRYPTO_MID_INTERVAL_MS` tick compute
//! the size-weighted global mid (2-of-3 quorum) via `marketdata::crypto_mid`,
//! producing `CryptoMid` onto `md.crypto_mid.v1`. The mid math itself is pure
//! and lives in `marketdata::crypto_mid`; this module owns the bus wiring and
//! the latest-per-venue state.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bus::{Consumer, Producer};
use contracts::proto::market::{CryptoMid, Quote};
use marketdata::crypto_mid::{compute_mid, CryptoMidResult};
use marketdata::decimal::parse_decimal;
use rust_decimal::Decimal;
use tracing::warn;

/// Consumer group for the crypto-mid task.
const GROUP: &str = "consolidator-crypto-mid";
/// Backoff after a consume error so a broker outage doesn't hot-loop the task.
const CONSUME_RETRY: Duration = Duration::from_secs(1);

const M_PRODUCED: &str = "consolidator_crypto_mid_produced_total";
const M_NO_QUORUM: &str = "consolidator_crypto_mid_no_quorum_total";
const M_CONSUME_ERR: &str = "consolidator_crypto_mid_consume_errors_total";
const M_PRODUCE_ERR: &str = "consolidator_crypto_mid_produce_errors_total";

/// Latest quote per venue (`Source as i32`) per instrument — the input
/// `compute_mid` needs each time the flush interval ticks.
type State = HashMap<String, HashMap<i32, Quote>>;

/// Env-driven config for the crypto-mid task (CLAUDE.md: no config constants
/// in code, every knob is an env var with a dev-safe default).
struct Config {
    /// USDT/USD rate used to fold Binance's USDT-quoted mid to USD. A real
    /// feed refines this later; for now it's a single env-configured rate.
    usdt_usd: Decimal,
    /// How old (by exchange clock) a quote may be and still count toward the
    /// quorum, in nanoseconds.
    staleness_ns: i64,
    /// How often to recompute and (maybe) produce a mid per instrument.
    interval: Duration,
}

impl Config {
    fn from_env() -> Self {
        let usdt_usd_raw = common::config::env_or("USDT_USD_RATE", "1.0");
        let usdt_usd = parse_decimal(&usdt_usd_raw).unwrap_or_else(|err| {
            warn!(
                error = %err,
                raw = %usdt_usd_raw,
                "invalid USDT_USD_RATE, defaulting to 1.0"
            );
            Decimal::ONE
        });
        let staleness_ms: i64 = common::config::env_parse("CRYPTO_STALENESS_MS", 5000);
        let interval_ms: u64 = common::config::env_parse("CRYPTO_MID_INTERVAL_MS", 1000);
        Self {
            usdt_usd,
            staleness_ns: staleness_ms.saturating_mul(1_000_000),
            interval: Duration::from_millis(interval_ms),
        }
    }
}

/// Run the quotes → crypto-mid loop forever.
pub async fn run(brokers: String) -> anyhow::Result<()> {
    describe_metrics();
    let config = Config::from_env();
    let consumer: Consumer<Quote> = Consumer::subscribe(&brokers, GROUP).context("subscribe")?;
    let producer = Producer::connect(&brokers).context("connect producer")?;
    let mut state: State = HashMap::new();
    let mut tick = tokio::time::interval(config.interval);

    loop {
        tokio::select! {
            received = consumer.recv() => match received {
                Ok(quote) => upsert(&mut state, quote),
                Err(err) => {
                    warn!(error = %err, "quote consume failed");
                    metrics::counter!(M_CONSUME_ERR).increment(1);
                    tokio::time::sleep(CONSUME_RETRY).await;
                }
            },
            _ = tick.tick() => {
                let now_ns = now_unix_ns();
                for (instrument_id, venues) in &state {
                    let quotes: Vec<Quote> = venues.values().cloned().collect();
                    match compute_mid(&quotes, now_ns, config.staleness_ns, config.usdt_usd) {
                        Some(result) => {
                            let mid = to_crypto_mid(&result, instrument_id, now_ns);
                            produce(&producer, mid).await;
                        }
                        None => metrics::counter!(M_NO_QUORUM).increment(1),
                    }
                }
            }
        }
    }
}

/// Record `quote` as the latest quote for its (instrument, venue). A newer
/// quote for a venue already in the map replaces the old one.
fn upsert(state: &mut State, quote: Quote) {
    state
        .entry(quote.instrument_id.clone())
        .or_default()
        .insert(quote.source, quote);
}

/// Pure mapping from a mid-computation result to the wire message. Extracted
/// so the field mapping (decimal -> canonical string) is unit-testable without
/// a broker.
fn to_crypto_mid(result: &CryptoMidResult, instrument_id: &str, ts_ns: i64) -> CryptoMid {
    CryptoMid {
        instrument_id: instrument_id.to_string(),
        ts_ns,
        mid: result.mid.to_string(),
        venue_deviation_bps: result.venue_deviation_bps.to_string(),
        venue_count: result.venue_count,
    }
}

async fn produce(producer: &Producer, mid: CryptoMid) {
    match producer.send(&mid).await {
        Ok(()) => metrics::counter!(M_PRODUCED).increment(1),
        Err(err) => {
            warn!(error = %err, "produce crypto mid failed");
            metrics::counter!(M_PRODUCE_ERR).increment(1);
        }
    }
}

fn now_unix_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or_default()
}

fn describe_metrics() {
    metrics::describe_counter!(M_PRODUCED, "crypto mids produced to md.crypto_mid.v1");
    metrics::describe_counter!(
        M_NO_QUORUM,
        "instrument ticks with venue quotes but no 2-of-3 quorum for a mid"
    );
    metrics::describe_counter!(M_CONSUME_ERR, "failures consuming md.quotes.v1");
    metrics::describe_counter!(M_PRODUCE_ERR, "failures producing md.crypto_mid.v1");
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::Source;
    use std::str::FromStr;

    fn quote(source: Source, instrument_id: &str, bid_px: &str) -> Quote {
        Quote {
            instrument_id: instrument_id.to_string(),
            source: source as i32,
            ts_event_ns: 1,
            ts_recv_ns: 1,
            bid_px: bid_px.to_string(),
            ask_px: bid_px.to_string(),
            bid_sz: "1".to_string(),
            ask_sz: "1".to_string(),
            seq: 1,
        }
    }

    #[test]
    fn to_crypto_mid_maps_decimal_fields_to_canonical_wire_strings() {
        let result = CryptoMidResult {
            mid: Decimal::from_str("30000.50").unwrap(),
            venue_deviation_bps: Decimal::from_str("1.5").unwrap(),
            venue_count: 3,
        };
        let mid = to_crypto_mid(&result, "BTC-USD.X", 1_700_000_000_000_000_000);
        assert_eq!(mid.instrument_id, "BTC-USD.X");
        assert_eq!(mid.ts_ns, 1_700_000_000_000_000_000);
        assert_eq!(mid.mid, "30000.50");
        assert_eq!(mid.venue_deviation_bps, "1.5");
        assert_eq!(mid.venue_count, 3);
    }

    #[test]
    fn upsert_two_venues_for_one_instrument_yields_a_two_entry_map() {
        let mut state: State = HashMap::new();
        upsert(&mut state, quote(Source::Coinbase, "BTC-USD.X", "100"));
        upsert(&mut state, quote(Source::Kraken, "BTC-USD.X", "101"));

        let venues = state.get("BTC-USD.X").expect("instrument present");
        assert_eq!(venues.len(), 2);
        assert_eq!(venues[&(Source::Coinbase as i32)].bid_px, "100");
        assert_eq!(venues[&(Source::Kraken as i32)].bid_px, "101");
    }

    #[test]
    fn upsert_replaces_the_prior_quote_for_the_same_venue() {
        let mut state: State = HashMap::new();
        upsert(&mut state, quote(Source::Coinbase, "BTC-USD.X", "100"));
        upsert(&mut state, quote(Source::Coinbase, "BTC-USD.X", "105"));

        let venues = state.get("BTC-USD.X").expect("instrument present");
        assert_eq!(venues.len(), 1);
        assert_eq!(venues[&(Source::Coinbase as i32)].bid_px, "105");
    }

    #[test]
    fn upsert_keeps_instruments_separate() {
        let mut state: State = HashMap::new();
        upsert(&mut state, quote(Source::Coinbase, "BTC-USD.X", "100"));
        upsert(&mut state, quote(Source::Coinbase, "ETH-USD.X", "3000"));

        assert_eq!(state.len(), 2);
        assert_eq!(state["BTC-USD.X"].len(), 1);
        assert_eq!(state["ETH-USD.X"].len(), 1);
    }
}
