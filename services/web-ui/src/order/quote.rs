//! The ticket's quote strip and the review step's indicative cost
//! (operator request, 2026-10-09).
//!
//! Every figure here is display only. It is computed from core-api's
//! `GET /market/quote/{id}`, the same touch the risk check prices the order
//! against, and it is never written into the request: the request still
//! carries only the prices the operator typed (principles 1 and 2). Money
//! stays `Decimal`, and the broker's strings render verbatim where they are
//! shown as-is. A missing, zero or one-sided quote is "no quote", never a
//! price.

use std::str::FromStr;

use rust_decimal::Decimal;

use crate::api::MarketQuoteView;
use crate::order::request::OrderRequest;

/// A quote older than this reads as stale: the risk check's default
/// freshness gate (`SUBMIT_MAX_QUOTE_AGE_NS`, 30 s; no overlay changes it).
pub const STALE_QUOTE_NS: i64 = 30_000_000_000;

/// The ticket refreshes its quote this often. core-api shares one answer per
/// instrument for 5 s, so this costs at most one paced broker call per 5 s.
pub const QUOTE_REFRESH_MS: u32 = 5_000;

/// A two-sided touch, parsed. `None` unless both sides are positive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Touch {
    pub bid: Decimal,
    pub ask: Decimal,
}

pub fn touch(v: &MarketQuoteView) -> Option<Touch> {
    let p = |s: &Option<String>| {
        s.as_deref()
            .and_then(|s| Decimal::from_str(s.trim()).ok())
            .filter(|d| *d > Decimal::ZERO)
    };
    Some(Touch {
        bid: p(&v.bid)?,
        ask: p(&v.ask)?,
    })
}

/// What the strip shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuoteStrip {
    /// The ticket's instrument is not resolved yet (still being typed).
    NoInstrument,
    Loading,
    /// The read failed, or the broker had no usable quote. The text says why.
    Unavailable(String),
    Quoted {
        bid: String,
        ask: String,
        /// `ask − bid`, at the quote's own scale.
        spread: String,
        /// The spread in basis points of the mid, 1 dp.
        spread_bps: String,
        mid: String,
        /// "3s old", or "time unknown".
        age: String,
        /// Older than [`STALE_QUOTE_NS`]: while the market is open, the risk
        /// check refuses a new (non-exit) order on it, and the strip says so.
        stale: bool,
        /// Bid at or above ask.
        crossed: bool,
        /// "broker latest quote" or "platform stream".
        source: String,
        /// "Last 1m close 334.58 (40s old)", or why there is none.
        last: String,
    },
}

fn age_text(age_ns: i64) -> String {
    let s = age_ns.max(0) / 1_000_000_000;
    if s < 90 {
        format!("{s}s old")
    } else if s < 90 * 60 {
        format!("{}m old", s / 60)
    } else if s < 36 * 3_600 {
        format!("{}h old", s / 3_600)
    } else {
        format!("{}d old", s / 86_400)
    }
}

/// Build the strip. `read` is the resource's value: `None` while loading,
/// `Some(Err)` when core-api could not be read.
pub fn quote_strip(read: Option<&Result<MarketQuoteView, String>>, now_ns: i64) -> QuoteStrip {
    let v = match read {
        None => return QuoteStrip::Loading,
        Some(Err(_)) => {
            return QuoteStrip::Unavailable("No quote: core-api could not be read.".into())
        }
        Some(Ok(v)) => v,
    };
    let Some(t) = touch(v) else {
        let why = match v.quote_unavailable.as_deref() {
            Some("broker_error") => "the broker could not be read",
            Some("no_venue") => "this instrument has no broker symbol",
            Some("no_quote") => "the broker has no quote for it",
            // A quote came back but a side was missing or zero: a quiet
            // book, often outside the session.
            _ => "the broker's quote is not two-sided",
        };
        return QuoteStrip::Unavailable(format!(
            "No quote: {why}. The risk check has none to price against either."
        ));
    };
    // Checked arithmetic throughout: a panic here takes the WASM ticket down.
    let (Some(mid), Some(spread)) = (
        t.bid
            .checked_add(t.ask)
            .and_then(|s| s.checked_div(Decimal::TWO)),
        t.ask.checked_sub(t.bid),
    ) else {
        return QuoteStrip::Unavailable("No quote: the broker's quote could not be read.".into());
    };
    let bps = spread
        .checked_div(mid)
        .and_then(|r| r.checked_mul(Decimal::from(10_000)))
        .map(|b| b.round_dp(1))
        .unwrap_or(Decimal::ZERO);
    let age_ns = v.quote_ts_ns.map(|ts| now_ns - ts);
    let last = match (
        &v.last_close,
        v.last_bar_open_ns,
        v.last_unavailable.as_deref(),
    ) {
        (Some(c), Some(ts), _) => {
            // A 1m bar opened at `ts` closes a minute later.
            let closed = ts.saturating_add(60_000_000_000);
            format!("Last 1m close {c} ({})", age_text(now_ns - closed))
        }
        (_, _, Some("none_recent")) => "No 1m bar in the last week".into(),
        (_, _, Some("no_marketdata")) => "Last close not available on this deployment".into(),
        _ => "Last close could not be read".into(),
    };
    QuoteStrip::Quoted {
        bid: v.bid.clone().unwrap_or_default(),
        ask: v.ask.clone().unwrap_or_default(),
        spread: spread.normalize().to_string(),
        spread_bps: format!("{} bps", bps.normalize()),
        mid: mid.normalize().to_string(),
        age: age_ns
            .map(age_text)
            .unwrap_or_else(|| "time unknown".into()),
        stale: age_ns.is_none_or(|a| a > STALE_QUOTE_NS),
        crossed: t.bid >= t.ask,
        source: match v.quote_source.as_deref() {
            Some("stream") => "platform stream".into(),
            _ => "broker latest quote".into(),
        },
        last,
    }
}

/// The review step's line for a **market** order: what it would cost at the
/// touch it is about to meet (the ask to buy, the bid to sell). `None` for any
/// other order type, or without a two-sided quote. It is not sent, and the
/// copy says the fill may differ.
pub fn indicative_market_cost(
    r: &OrderRequest,
    q: Option<&MarketQuoteView>,
    now_ns: i64,
) -> Option<String> {
    if r.order_type != "market" {
        return None;
    }
    let v = q?;
    let t = touch(v)?;
    let (px, side_word) = if r.side == "buy" {
        (t.ask, "ask")
    } else {
        (t.bid, "bid")
    };
    let age = v
        .quote_ts_ns
        .map(|ts| format!("quote {}", age_text(now_ns - ts)))
        .unwrap_or_else(|| "quote time unknown".into());
    let tail = "Indicative only: not sent, and the fill may differ.";
    if let Some(qty) = r
        .qty
        .as_deref()
        .and_then(|s| Decimal::from_str(s.trim()).ok())
    {
        // Checked: the ticket does not bound size, and an overflow here
        // would panic the WASM ticket at review. Too large to price is no
        // line.
        let cost = qty.checked_mul(px)?.round_dp(2);
        return Some(format!(
            "≈ ${} at the {side_word} {px} ({age}). {tail}",
            crate::components::account_panel::format_money_abs(cost).trim_start_matches('$')
        ));
    }
    if let Some(n) = r
        .notional
        .as_deref()
        .and_then(|s| Decimal::from_str(s.trim()).ok())
    {
        let units = n.checked_div(px)?.round_dp(6).normalize();
        return Some(format!(
            "≈ {units} units at the {side_word} {px} ({age}). {tail}"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_760_000_000_000_000_000;

    fn view(bid: Option<&str>, ask: Option<&str>, age_s: i64) -> MarketQuoteView {
        MarketQuoteView {
            instrument_id: "AAPL.US".into(),
            checked_at_ns: NOW,
            bid: bid.map(Into::into),
            ask: ask.map(Into::into),
            quote_ts_ns: Some(NOW - age_s * 1_000_000_000),
            quote_source: Some("broker".into()),
            quote_unavailable: None,
            last_close: Some("334.58".into()),
            last_bar_open_ns: Some(NOW - 100 * 1_000_000_000),
            last_unavailable: None,
        }
    }

    #[test]
    fn a_two_sided_quote_shows_spread_mid_and_last() {
        let s = quote_strip(Some(&Ok(view(Some("334.60"), Some("334.64"), 3))), NOW);
        assert_eq!(
            s,
            QuoteStrip::Quoted {
                bid: "334.60".into(),
                ask: "334.64".into(),
                spread: "0.04".into(),
                spread_bps: "1.2 bps".into(),
                mid: "334.62".into(),
                age: "3s old".into(),
                stale: false,
                crossed: false,
                source: "broker latest quote".into(),
                last: "Last 1m close 334.58 (40s old)".into(),
            }
        );
    }

    #[test]
    fn stale_crossed_and_crypto_scale() {
        let QuoteStrip::Quoted { stale, .. } =
            quote_strip(Some(&Ok(view(Some("1"), Some("2"), 31))), NOW)
        else {
            panic!()
        };
        assert!(stale, "older than the risk check's 30 s gate");
        let QuoteStrip::Quoted { crossed, .. } =
            quote_strip(Some(&Ok(view(Some("2"), Some("2"), 1))), NOW)
        else {
            panic!()
        };
        assert!(crossed, "a locked book is flagged");
        let QuoteStrip::Quoted {
            spread,
            mid,
            spread_bps,
            ..
        } = quote_strip(Some(&Ok(view(Some("63723.14"), Some("63763.70"), 1))), NOW)
        else {
            panic!()
        };
        assert_eq!((spread.as_str(), mid.as_str()), ("40.56", "63743.42"));
        assert_eq!(spread_bps, "6.4 bps");
    }

    /// Absent, zero and one-sided are all "no quote", never a price.
    #[test]
    fn no_quote_is_said_never_priced() {
        assert_eq!(quote_strip(None, NOW), QuoteStrip::Loading);
        assert!(matches!(
            quote_strip(Some(&Err("x".into())), NOW),
            QuoteStrip::Unavailable(w) if w.contains("core-api could not be read")
        ));
        for (bid, ask) in [(Some("0"), Some("0")), (Some("334.6"), None), (None, None)] {
            assert!(matches!(
                quote_strip(Some(&Ok(view(bid, ask, 1))), NOW),
                QuoteStrip::Unavailable(_)
            ));
        }
        let mut v = view(None, None, 1);
        v.quote_unavailable = Some("broker_error".into());
        assert!(matches!(
            quote_strip(Some(&Ok(v)), NOW),
            QuoteStrip::Unavailable(w) if w.contains("the broker could not be read")
        ));
    }

    fn req(
        order_type: &str,
        side: &str,
        qty: Option<&str>,
        notional: Option<&str>,
    ) -> OrderRequest {
        OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: side.into(),
            order_type: order_type.into(),
            order_class: String::new(),
            qty: qty.map(Into::into),
            notional: notional.map(Into::into),
            limit_price: None,
            stop_price: None,
            take_profit: None,
            stop_loss: None,
            time_in_force: "day".into(),
            extended_hours: false,
            client_order_id: "t".into(),
            idea_id: None,
            protective_stop_px: None,
        }
    }

    #[test]
    fn a_market_order_is_priced_at_the_touch_it_meets() {
        let q = view(Some("334.60"), Some("334.64"), 3);
        let buy =
            indicative_market_cost(&req("market", "buy", Some("2"), None), Some(&q), NOW).unwrap();
        assert!(
            buy.starts_with("≈ $669.28 at the ask 334.64 (quote 3s old)."),
            "{buy}"
        );
        assert!(buy.contains("not sent"), "{buy}");
        let sell =
            indicative_market_cost(&req("market", "sell", Some("1"), None), Some(&q), NOW).unwrap();
        assert!(sell.starts_with("≈ $334.60 at the bid 334.60"), "{sell}");
        let dollars =
            indicative_market_cost(&req("market", "buy", None, Some("15")), Some(&q), NOW).unwrap();
        assert!(
            dollars.starts_with("≈ 0.044824 units at the ask"),
            "{dollars}"
        );
        // Not a market order, or no usable quote: nothing.
        assert_eq!(
            indicative_market_cost(&req("limit", "buy", Some("1"), None), Some(&q), NOW),
            None
        );
        assert_eq!(
            indicative_market_cost(&req("market", "buy", Some("1"), None), None, NOW),
            None
        );
        // Too large to price is no line, never a panic.
        let max = Decimal::MAX.to_string();
        assert_eq!(
            indicative_market_cost(&req("market", "buy", Some(&max), None), Some(&q), NOW),
            None
        );
        let tiny = view(Some("0.0000001"), Some("0.0000001"), 1);
        assert_eq!(
            indicative_market_cost(&req("market", "buy", None, Some(&max)), Some(&tiny), NOW),
            None
        );
        let zero = view(Some("0"), Some("0"), 1);
        assert_eq!(
            indicative_market_cost(&req("market", "buy", Some("1"), None), Some(&zero), NOW),
            None
        );
    }
}
