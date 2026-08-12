//! The streaming last-value quote cache, as a second source for the risk
//! engine's freshness gate.
//!
//! `submit::config`'s `max_quote_age_ns` has always carried this note:
//!
//! > Defaults generously because slice D sources the quote from Alpaca's REST
//! > latest-quote endpoint, which lags several seconds (crypto especially) — a
//! > tight window would reject every order as stale. Tighten this once slice
//! > G's streaming last-value cache lands (sub-second quotes).
//!
//! Slice G landed; core-api was never switched over, and "lags several
//! seconds" turned out to understate crypto badly. Sampling Alpaca's
//! `/v1beta3/crypto/us/latest/quotes` for BTC/USD every 3s for 90s on
//! 2026-08-12 returned **9 distinct quote timestamps across 30 samples**:
//! median age 6.6s, max 43.8s, and **5 of 30 samples over the 30s gate**. The
//! endpoint publishes in bursts, so roughly one crypto order in six was
//! rejected `stale_quote` — while `lvc:quote:BTC-USD.X` held a Coinbase/Kraken
//! quote 169ms old, from this platform's own feed handlers.
//!
//! So the gate was not wrong and the bound was not really the problem: the
//! *input* was. This reads the same cache the gateway writes and hands the risk
//! engine whichever observation is actually more recent.
//!
//! **This can only improve the quote, never degrade it.** Every failure path —
//! no cache configured, Redis unreachable, timeout, malformed entry, missing
//! key — yields `None`, and [`freshest`] then returns the REST quote exactly as
//! before. An order is never blocked because a cache is down; that would trade
//! a stale-quote rejection for an outage-shaped one.

use std::time::Duration;

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::risk::context::Touch;

/// How long the order path will wait on the cache before giving up on it.
///
/// Small on purpose. This sits inline in order submission, and a hung Redis
/// must not become a hung order — core-api has already been observed sitting at
/// "Placing…" forever when a bus dependency was unreachable, and that is a far
/// worse failure than the stale-quote rejection this is fixing. The read is a
/// single `GET` against an in-cluster cache; anything beyond this is
/// pathological, and falling back to the REST quote costs nothing.
const READ_TIMEOUT: Duration = Duration::from_millis(250);

/// The gateway's `lvc:quote:{instrument_id}` payload
/// (`gateway::events::QuoteUpdate`, written by `gateway::lvc::set_quote`).
///
/// Deserialized structurally rather than shared as a type: the gateway's copy is
/// service-local by deliberate design (see its `events.rs` module doc), and
/// core-api needs exactly three of its fields. Every field is `default`ed so a
/// mid-only crypto entry — `bid_px`/`ask_px` empty — parses and is then rejected
/// below for want of a two-sided touch, rather than failing the whole read and
/// looking like a cache outage.
#[derive(Debug, Deserialize)]
struct CachedQuote {
    #[serde(default)]
    bid_px: String,
    #[serde(default)]
    ask_px: String,
    #[serde(default)]
    ts_ns: i64,
}

/// Parse one cache entry into a `Touch`.
///
/// `None` unless the entry carries a genuine two-sided touch. A quote with no
/// bid or no ask cannot answer a marketability question, and `Touch` has no way
/// to say "half known" — the mid-only crypto entries carried on
/// `md.crypto_mid.v1` are exactly that shape, so this is a real case and not
/// defensive padding.
fn parse(raw: &str) -> Option<Touch> {
    let q: CachedQuote = serde_json::from_str(raw).ok()?;
    let bid = Decimal::from_str_exact(q.bid_px.trim()).ok()?;
    let ask = Decimal::from_str_exact(q.ask_px.trim()).ok()?;
    if q.ts_ns <= 0 {
        return None;
    }
    Some(Touch {
        bid,
        ask,
        ts_ns: q.ts_ns,
    })
}

/// Which quote the risk engine should gate on: whichever was observed later.
///
/// Ties go to the REST quote. It is the execution venue's own book, so when
/// there is nothing to choose between them on recency, prefer the one whose
/// touch the order will actually meet. That matters for the marketability
/// check: Alpaca's crypto spread is materially wider than a Coinbase/Kraken
/// touch (observed 2026-08-12: Alpaca 63723.14/63763.70 against Coinbase
/// 63745.88/63745.89), so the cached quote is a better *clock* but not
/// automatically a better *book*. Recency is what the freshness gate is about,
/// and a 40-second-old book is the worse error by far.
pub fn freshest(rest: Option<Touch>, cached: Option<Touch>) -> Option<Touch> {
    match (rest, cached) {
        (Some(r), Some(c)) => {
            if c.ts_ns > r.ts_ns {
                Some(c)
            } else {
                Some(r)
            }
        }
        (Some(r), None) => Some(r),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

/// Read `lvc:quote:{instrument_id}`, or `None` on any failure.
///
/// Never returns an error: see the module doc. Failures are logged at `warn`
/// (at most once per order, so low volume) because a permanently-unreachable
/// cache is a deployment fault that would otherwise be invisible — the order
/// path would silently go on using stale REST quotes, which is precisely the
/// condition this module exists to end.
pub async fn read(conn: &redis::aio::MultiplexedConnection, instrument_id: &str) -> Option<Touch> {
    use redis::AsyncCommands;
    let key = format!("lvc:quote:{instrument_id}");
    let mut conn = conn.clone();
    let fut = async { conn.get::<_, Option<String>>(&key).await };
    match tokio::time::timeout(READ_TIMEOUT, fut).await {
        Ok(Ok(Some(raw))) => {
            let parsed = parse(&raw);
            if parsed.is_none() {
                tracing::warn!(
                    key = %key,
                    "quote cache entry present but not a two-sided touch; using the REST quote"
                );
            }
            parsed
        }
        // A key that is simply absent is ordinary: nothing has published a quote
        // for this instrument yet. Not worth a warning per order.
        Ok(Ok(None)) => None,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, key = %key, "quote cache read failed; using the REST quote");
            None
        }
        Err(_) => {
            tracing::warn!(
                key = %key,
                timeout_ms = READ_TIMEOUT.as_millis() as u64,
                "quote cache read timed out; using the REST quote"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn touch(ts_ns: i64) -> Touch {
        Touch {
            bid: Decimal::from(1),
            ask: Decimal::from(2),
            ts_ns,
        }
    }

    /// The defect this module exists for: a REST quote old enough to trip the
    /// 30s gate, alongside a sub-second cache entry.
    #[test]
    fn the_newer_cached_quote_wins_over_a_stale_rest_quote() {
        let rest = touch(1_000_000_000_000);
        let cached = touch(1_000_060_000_000);
        assert_eq!(
            freshest(Some(rest), Some(cached)).unwrap().ts_ns,
            1_000_060_000_000
        );
    }

    /// The cache must never drag the quote backwards. A stale cache entry
    /// (nothing published for this instrument in a while) alongside a fresh REST
    /// quote has to leave the REST quote in place.
    #[test]
    fn a_stale_cached_quote_never_displaces_a_newer_rest_quote() {
        let rest = touch(2_000_000_000_000);
        let cached = touch(1_000_000_000_000);
        assert_eq!(
            freshest(Some(rest), Some(cached)).unwrap().ts_ns,
            2_000_000_000_000
        );
    }

    /// Equal timestamps favour the execution venue's own book.
    #[test]
    fn a_tie_prefers_the_rest_quote_because_it_is_the_execution_venue() {
        let rest = Touch {
            bid: Decimal::from(10),
            ask: Decimal::from(20),
            ts_ns: 5,
        };
        let cached = Touch {
            bid: Decimal::from(11),
            ask: Decimal::from(12),
            ts_ns: 5,
        };
        let picked = freshest(Some(rest), Some(cached)).unwrap();
        assert_eq!(picked.bid, Decimal::from(10));
        assert_eq!(picked.ask, Decimal::from(20));
    }

    /// Cache miss/failure must leave today's behaviour untouched.
    #[test]
    fn no_cached_quote_leaves_the_rest_quote_alone() {
        assert_eq!(freshest(Some(touch(7)), None).unwrap().ts_ns, 7);
    }

    /// With no REST quote the cache is strictly better than nothing — that case
    /// previously degraded to no quote at all, which skips the freshness gate
    /// entirely.
    #[test]
    fn a_cached_quote_is_used_when_the_rest_call_yielded_nothing() {
        assert_eq!(freshest(None, Some(touch(9))).unwrap().ts_ns, 9);
    }

    #[test]
    fn no_quote_anywhere_is_still_no_quote() {
        assert!(freshest(None, None).is_none());
    }

    /// Captured shape of a real `lvc:quote:BTC-USD.X` entry, read out of the
    /// running cluster's Redis on 2026-08-12.
    #[test]
    fn parses_a_real_cache_entry() {
        let raw = r#"{"instrument_id":"BTC-USD.X","bid_px":"63745.88","bid_sz":"0.13292462","ask_px":"63745.89","ask_sz":"0.25859611","mid":"","ts_ns":1786507862664718000}"#;
        let t = parse(raw).unwrap();
        assert_eq!(t.bid, Decimal::from_str("63745.88").unwrap());
        assert_eq!(t.ask, Decimal::from_str("63745.89").unwrap());
        assert_eq!(t.ts_ns, 1786507862664718000);
    }

    /// A mid-only crypto entry has no two-sided touch. It must be skipped, not
    /// turned into a half-quote — and not treated as a parse failure either.
    #[test]
    fn a_mid_only_entry_is_not_a_touch() {
        let raw = r#"{"instrument_id":"ETH-USD.X","bid_px":"","bid_sz":"","ask_px":"","ask_sz":"","mid":"1884.07","ts_ns":1786507862664718000}"#;
        assert!(parse(raw).is_none());
    }

    /// Money must not round-trip through f64 (CLAUDE.md principle 4).
    #[test]
    fn money_is_parsed_exactly_not_via_float() {
        let raw = r#"{"bid_px":"63745.123456789","ask_px":"63745.987654321","ts_ns":1}"#;
        let t = parse(raw).unwrap();
        assert_eq!(t.bid.to_string(), "63745.123456789");
        assert_eq!(t.ask.to_string(), "63745.987654321");
    }

    #[test]
    fn a_zero_timestamp_is_rejected_rather_than_read_as_1970() {
        // ts_ns 0 would otherwise present as ~56 years of age and reject every
        // order it touched.
        let raw = r#"{"bid_px":"1","ask_px":"2","ts_ns":0}"#;
        assert!(parse(raw).is_none());
    }

    #[test]
    fn garbage_is_skipped_not_fatal() {
        assert!(parse("not json").is_none());
        assert!(parse(r#"{"bid_px":"abc","ask_px":"2","ts_ns":1}"#).is_none());
    }
}
