//! Pure crypto global-mid math: the size-weighted mid across the 2-of-3 global
//! venue quorum (Coinbase/Kraken/Binance), plus the exec-venue (Alpaca) mid's
//! deviation from it. No websocket or bus code lives here — the consolidator
//! task feeds this the latest `Quote` per venue and produces `CryptoMid`.
//!
//! All arithmetic is `rust_decimal::Decimal`; money never passes through f64
//! (CLAUDE.md). Binance quotes USDT, so its contribution is folded to USD via
//! `usdt_usd` before it's weighted alongside Coinbase/Kraken.

use rust_decimal::Decimal;

use contracts::proto::market::{Quote, Source};

use crate::decimal::parse_decimal;

/// The three venues that make up the global quorum. Alpaca is the
/// execution-venue reference for deviation, never a quorum member.
const GLOBAL_VENUES: [i32; 3] = [
    Source::Coinbase as i32,
    Source::Kraken as i32,
    Source::Binance as i32,
];

/// Minimum number of fresh global-venue quotes required to emit a mid.
const QUORUM: usize = 2;

/// Decimal places the emitted global mid is rounded to.
///
/// Eight, because that is the finest subdivision any USD-quoted crypto here
/// actually trades in (one satoshi is 1e-8 BTC), so nothing real is lost —
/// while the unrounded quotient carries 28 significant digits of pure division
/// artifact. Deliberately generous rather than the 2 decimals a USD price
/// suggests: this value feeds strategy evaluation as well as the quote table,
/// and a low-priced asset added to the registry later would be destroyed by
/// rounding to cents.
const MID_SCALE: u32 = 8;

/// Result of [`compute_mid`] for one instrument.
pub struct CryptoMidResult {
    /// Size-weighted global mid across the fresh quorum venues, USD terms.
    pub mid: Decimal,
    /// Alpaca exec-venue mid's deviation from the global mid, in bps. Zero
    /// when there is no fresh Alpaca quote to compare against.
    pub venue_deviation_bps: Decimal,
    /// Number of fresh global venues behind `mid` (the quorum size, 2 or 3).
    pub venue_count: u32,
}

/// One venue's contribution to the weighted mid: its own mid price (already
/// USD-folded) and its top-of-book liquidity weight.
struct VenueMid {
    mid: Decimal,
    weight: Decimal,
}

/// True iff `q` is within `staleness_ns` of `now_ns` by exchange clock.
///
/// Accepted assumption: a `ts_event_ns` in the future relative to `now_ns`
/// (clock skew) makes the difference negative, which is always `<=
/// staleness_ns`, so the quote is treated as fresh. The upstream exchange
/// clock is trusted; this is not re-validated here.
fn is_fresh(q: &Quote, now_ns: i64, staleness_ns: i64) -> bool {
    now_ns - q.ts_event_ns <= staleness_ns
}

/// Compute one venue's mid price and top-of-book weight from a quote. Returns
/// `None` if any of the four money fields fails to parse — an unparseable
/// quote is unusable and the caller skips it rather than erroring.
fn venue_mid(q: &Quote, usdt_usd: Decimal) -> Option<VenueMid> {
    let bid_px = parse_decimal(&q.bid_px).ok()?;
    let ask_px = parse_decimal(&q.ask_px).ok()?;
    let bid_sz = parse_decimal(&q.bid_sz).ok()?;
    let ask_sz = parse_decimal(&q.ask_sz).ok()?;

    let mut mid = (bid_px + ask_px) / Decimal::TWO;
    if q.source == Source::Binance as i32 {
        mid *= usdt_usd; // Binance quotes USDT; fold to USD.
    }
    let weight = bid_sz + ask_sz;
    Some(VenueMid { mid, weight })
}

/// Mid price of a single quote, unfolded (used for the Alpaca deviation
/// reference, which is already USD-denominated).
fn simple_mid(q: &Quote) -> Option<Decimal> {
    let bid_px = parse_decimal(&q.bid_px).ok()?;
    let ask_px = parse_decimal(&q.ask_px).ok()?;
    Some((bid_px + ask_px) / Decimal::TWO)
}

/// Compute the global mid from the latest `Quote` per venue for ONE
/// instrument. `quotes` holds at most one quote per venue (the caller's
/// latest-per-venue view), and may include an Alpaca quote used only for the
/// deviation reference — Alpaca never counts toward the quorum.
///
/// Returns `None` when fewer than 2 of the 3 global venues (Coinbase/Kraken/
/// Binance) have a fresh, parseable quote — the 2-of-3 quorum.
///
/// `venue_deviation_bps` is currently ALWAYS `0` in production: the deviation
/// path needs a fresh `Source::AlpacaCrypto` quote on `md.quotes.v1`, and
/// nothing produces one yet (no Alpaca-crypto-quote producer exists as of
/// phase 1 — tracked follow-up). The global mid itself (`mid`, `venue_count`)
/// is fully computed and correct today; only the deviation reference is
/// pending its producer.
pub fn compute_mid(
    quotes: &[Quote],
    now_ns: i64,
    staleness_ns: i64,
    usdt_usd: Decimal,
) -> Option<CryptoMidResult> {
    let fresh_global: Vec<VenueMid> = quotes
        .iter()
        .filter(|q| GLOBAL_VENUES.contains(&q.source))
        .filter(|q| is_fresh(q, now_ns, staleness_ns))
        .filter_map(|q| venue_mid(q, usdt_usd))
        .collect();

    if fresh_global.len() < QUORUM {
        return None;
    }
    let venue_count = fresh_global.len() as u32;

    let total_weight: Decimal = fresh_global.iter().map(|v| v.weight).sum();
    let global_mid = if total_weight.is_zero() {
        // Guard the divide-by-zero: fall back to the unweighted mean.
        let sum: Decimal = fresh_global.iter().map(|v| v.mid).sum();
        sum / Decimal::from(fresh_global.len() as u64)
    } else {
        let weighted_sum: Decimal = fresh_global.iter().map(|v| v.mid * v.weight).sum();
        weighted_sum / total_weight
    };
    // Both branches are a division, and `rust_decimal` carries a division out
    // to its full 28-significant-digit capacity. Unrounded, a perfectly
    // ordinary ETH mid serializes as `1884.0735810588005061422811814` and the
    // Dashboard renders all 28 digits verbatim (observed live 2026-08-11) —
    // digits past a few decimals are an artifact of the quotient, not
    // agreement between venues that could possibly support them.
    //
    // Rounded, not truncated, so the value stays the nearest representable mid
    // rather than being biased downward every tick. `normalize` then drops
    // trailing zeros so an exact mid reads `63592.845`, not `63592.84500000`.
    let global_mid = global_mid.round_dp(MID_SCALE).normalize();

    // Guard the divide-by-zero: rust_decimal panics on Div by zero (no f64
    // inf), and a zero global mid (e.g. both quorum venues quoting "0") makes
    // a deviation ratio against it undefined, so treat it as no deviation.
    let venue_deviation_bps = if global_mid.is_zero() {
        Decimal::ZERO
    } else {
        quotes
            .iter()
            .find(|q| q.source == Source::AlpacaCrypto as i32 && is_fresh(q, now_ns, staleness_ns))
            .and_then(simple_mid)
            .map(|alpaca_mid| (alpaca_mid - global_mid) / global_mid * Decimal::from(10_000))
            .unwrap_or(Decimal::ZERO)
    };

    Some(CryptoMidResult {
        mid: global_mid,
        venue_deviation_bps,
        venue_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The feed report's quorum (`contracts::feeds`) is this one.
    #[test]
    fn the_quorum_matches_the_feed_report() {
        assert_eq!(QUORUM, contracts::feeds::MID_QUORUM);
    }
    use std::str::FromStr;

    const NOW: i64 = 1_700_000_000_000_000_000;
    const FRESH_NS: i64 = NOW - 1_000_000_000; // 1s old, well within staleness
    const STALE_NS: i64 = NOW - 100_000_000_000; // 100s old
    const STALENESS_BOUND: i64 = 5_000_000_000; // 5s

    fn quote(
        source: Source,
        ts_event_ns: i64,
        bid_px: &str,
        ask_px: &str,
        bid_sz: &str,
        ask_sz: &str,
    ) -> Quote {
        Quote {
            instrument_id: "BTC-USD.X".to_string(),
            source: source as i32,
            ts_event_ns,
            ts_recv_ns: ts_event_ns,
            bid_px: bid_px.to_string(),
            ask_px: ask_px.to_string(),
            bid_sz: bid_sz.to_string(),
            ask_sz: ask_sz.to_string(),
            seq: 1,
        }
    }

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn two_equal_size_fresh_venues_mid_is_mean_and_quorum_is_two() {
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::Kraken, FRESH_NS, "200", "200", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid, dec("150"));
        assert_eq!(result.venue_count, 2);
        assert_eq!(result.venue_deviation_bps, Decimal::ZERO);
    }

    /// A weighted mean whose quotient does not terminate. Unrounded,
    /// `rust_decimal` returns 28 significant digits and the Dashboard printed
    /// every one of them (`1884.0735810588005061422811814`, live 2026-08-11).
    #[test]
    fn a_non_terminating_quotient_is_rounded_not_carried_to_28_digits() {
        // Weights 1 and 2 over mids 100 and 101 => 302/3, which never
        // terminates in base 10.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "0"),
            quote(Source::Kraken, FRESH_NS, "101", "101", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid.scale(), MID_SCALE, "rounded to the fixed scale");
        assert_eq!(result.mid, dec("100.66666667"), "rounded, not truncated");
    }

    /// Rounding must not leave padding on a mid that was already exact.
    #[test]
    fn an_exact_mid_keeps_no_trailing_zeros() {
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::Kraken, FRESH_NS, "101", "101", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid.to_string(), "100.5");
    }

    #[test]
    fn size_weighting_favors_the_heavier_venue() {
        // mid 100 weight 3 (bid_sz 2 + ask_sz 1) + mid 200 weight 1 (bid_sz 1
        // + ask_sz 0) => (100*3 + 200*1) / 4 = 125.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "2", "1"),
            quote(Source::Kraken, FRESH_NS, "200", "200", "1", "0"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid, dec("125"));
        assert_eq!(result.venue_count, 2);
    }

    #[test]
    fn only_one_fresh_global_venue_fails_quorum() {
        let quotes = vec![quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1")];
        assert!(compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).is_none());
    }

    #[test]
    fn staleness_excludes_an_old_quote_dropping_below_quorum() {
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::Kraken, STALE_NS, "200", "200", "1", "1"),
        ];
        assert!(compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).is_none());
    }

    #[test]
    fn binance_usdt_fold_shifts_its_contribution() {
        // Binance mid 100 (USDT) folded at 1.01 => 101 USD, weight 1.
        // Coinbase mid 100 USD, weight 1. Weighted mean = (100 + 101) / 2 = 100.5.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "0"),
            quote(Source::Binance, FRESH_NS, "100", "100", "1", "0"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, dec("1.01")).unwrap();
        assert_eq!(result.mid, dec("100.50"));
    }

    #[test]
    fn deviation_sign_and_magnitude_vs_fresh_alpaca_quote() {
        // Global mid 100 (Coinbase + Kraken equal-weighted). Alpaca mid 101 ->
        // deviation = (101 - 100) / 100 * 10000 = 100 bps.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::Kraken, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::AlpacaCrypto, FRESH_NS, "100.50", "101.50", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid, dec("100"));
        assert_eq!(result.venue_deviation_bps, dec("100"));
    }

    #[test]
    fn no_fresh_alpaca_quote_deviation_is_zero() {
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::Kraken, FRESH_NS, "100", "100", "1", "1"),
            quote(Source::AlpacaCrypto, STALE_NS, "200", "200", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.venue_deviation_bps, Decimal::ZERO);
    }

    #[test]
    fn unparseable_money_field_skips_that_venue_and_can_drop_quorum() {
        let mut bad = quote(Source::Kraken, FRESH_NS, "not-a-number", "100", "1", "1");
        bad.bid_px = "not-a-number".to_string();
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "1", "1"),
            bad,
        ];
        // Kraken is unusable -> only 1 usable global venue -> quorum fails.
        assert!(compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).is_none());
    }

    #[test]
    fn zero_global_mid_guards_deviation_division_instead_of_panicking() {
        // Both quorum venues quote 0/0 -> global_mid is zero. A fresh Alpaca
        // quote would otherwise divide by that zero global_mid, which
        // rust_decimal panics on (unlike f64's inf). Must not panic, and the
        // deviation ratio against an undefined zero reference is ZERO.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "0", "0", "1", "1"),
            quote(Source::Kraken, FRESH_NS, "0", "0", "1", "1"),
            quote(Source::AlpacaCrypto, FRESH_NS, "100", "100", "1", "1"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid, Decimal::ZERO);
        assert_eq!(result.venue_deviation_bps, Decimal::ZERO);
    }

    #[test]
    fn zero_weight_falls_back_to_unweighted_mean() {
        // Both venues report zero top-of-book size -> total weight is zero ->
        // guard divides by venue count instead: (100 + 200) / 2 = 150.
        let quotes = vec![
            quote(Source::Coinbase, FRESH_NS, "100", "100", "0", "0"),
            quote(Source::Kraken, FRESH_NS, "200", "200", "0", "0"),
        ];
        let result = compute_mid(&quotes, NOW, STALENESS_BOUND, Decimal::ONE).unwrap();
        assert_eq!(result.mid, dec("150"));
        assert_eq!(result.venue_count, 2);
    }
}
