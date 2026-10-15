//! The overnight-gap gate's pure half (`F-11`, `F-22`): the price it judges an
//! order at, the position it projects, and the labels it counts.
//!
//! The async orchestration (the statistic, ledger, account, quote and bar
//! reads, in that order) is `submit::http::overnight_gap_gate`. Every input
//! it reads is optional in practice, and each missing one is a
//! [`GateUnknown`] rather than a zero or a guess: a fabricated equity, price
//! or position would give a confident verdict about a number nobody measured.
//! An Unknown is allowed and counted by reason (F-11's policy, kept by the
//! operator on 2026-10-10), never silently.
//!
//! **What `F-22` changed.** The gate used to price an order at its limit, else
//! at the quote cache's mid. The cache carries no equity quotes (only the
//! crypto venues produce `md.quotes.v1`) and bot-runtime sends market entries,
//! so every bot equity entry read Unknown and was allowed: the gap limit held
//! only for limit orders. A market entry is now priced by [`gap_price`]:
//!
//! 1. a limit above zero, as before;
//! 2. else the order path's own risk quote (`quote_view::risk_quote`, the read
//!    `build_market_context` makes anyway and now reuses), when it is two-sided
//!    and current by [`bar_price_is_current`]. The price is the HIGHER side,
//!    `max(bid, ask)`, never the mid: the gap loss grows with the price, so the
//!    mid would understate it. A stop order is raised to its trigger;
//! 3. else the newest stored 1m close, when it is current;
//! 4. else [`GateUnknown::StalePrice`] if a quote or bar existed but was old,
//!    or [`GateUnknown::NoPrice`] if none did.
//!
//! **`F-29`.** A dollar-sized (notional-only) order is sized at the gate's own
//! price: `notional / price` shares ([`OrderSize`], [`shares`]). bot-runtime's
//! DCA buys are notional market orders, and until 2026-10-15 they were
//! [`GateUnknown::NoSize`], allowed unchecked (operator decision,
//! 2026-10-10, reversed by the operator 2026-10-15: "fix the overnight gap
//! check for f-29"). A DCA spec could build an over-budget position one buy
//! at a time. Priced at the quote's higher side, a buy's dollars come to the
//! shares it buys at the ask, so its own exposure is its notional; an order
//! the gate cannot price is `NoPrice` or `StalePrice`, as a share-sized one
//! is. `NoSize` is now an order with neither size.
//!
//! **`F-28`.** A verdict also says whether the order [`reduces`] the
//! position. A reducing `Breach` is allowed from every principal and counted
//! (`overnight_gap_breach_allowed_total{reason="reduces_position"}`):
//! refusing it would keep the larger position.
//!
//! **`F-27`.** The price above is the ORDER's. Shares already held, and kept
//! by the order, are worth the market, not the order's limit or stop, so
//! [`price_position`] values the two parts apart: the held part at the
//! market's price ([`held_price`]: the quote's higher side, else the bar),
//! the order's own shares at the order's price. Before, one price valued
//! the whole position: a buy limit far under the bid made what was held
//! look cheaper than it is (holding 100 SOXL at 106 and adding 10 at 50 was
//! judged as 110 x 50), and a sell limit far above it made it dearer. When
//! no market price is current, the held part falls back to the order's
//! price, as before, and is counted ([`HeldPrice::Unpriced`]).

use rust_decimal::Decimal;

use crate::risk::context::Touch;
use crate::risk::gap_stats::UnknownReason;
use crate::risk::overnight_gap::GapVerdict;
use crate::risk::request::OrderRequest;
use crate::submit::gap_check::bar_price_is_current;

/// Which input priced a verdict. Its [`Self::as_str`] is the
/// `overnight_gap_priced_total{source}` label and the refusal's wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceSource {
    /// The order's own limit price.
    Limit,
    /// The risk quote's higher side.
    Quote,
    /// The newest stored 1m close.
    Bar,
}

impl PriceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            PriceSource::Limit => "limit",
            PriceSource::Quote => "quote",
            PriceSource::Bar => "bar",
        }
    }
}

/// Why the gate could not judge an order. Allowed and counted, never a
/// refusal: failing closed would block every instrument the statistics job
/// has not measured yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateUnknown {
    /// The statistic itself, by the stats route's own reasons.
    Stat(UnknownReason),
    /// No marketdata pool, or its statistics read failed.
    MarketdataUnavailable,
    /// Not in the registry: the risk engine refuses it on its own terms.
    UnknownInstrument,
    /// The ledger's net position could not be read.
    LedgerUnavailable,
    /// Neither a quantity nor a notional: the risk engine refuses it.
    NoSize,
    /// A quantity or notional that is not a positive decimal: the risk
    /// engine refuses it.
    BadSize,
    /// The account's equity could not be read.
    AccountUnavailable,
    /// Neither a quote nor a bar to price the order at.
    NoPrice,
    /// A quote or bar existed, but had missed too much regular trading.
    StalePrice,
}

impl GateUnknown {
    /// The `overnight_gap_unknown{reason}` label. The statistic's three keep
    /// the exact bytes they had before `F-22` (`format!("{reason:?}")`), so a
    /// dashboard or alert on them reads on; the rest are new, in the same
    /// PascalCase. `NoRow` now means only a missing statistics row: before
    /// `F-22` every other unknown was counted under it too.
    pub fn label(self) -> &'static str {
        match self {
            GateUnknown::Stat(UnknownReason::NoRow) => "NoRow",
            GateUnknown::Stat(UnknownReason::TooFewSamples) => "TooFewSamples",
            GateUnknown::Stat(UnknownReason::Stale) => "Stale",
            GateUnknown::MarketdataUnavailable => "MarketdataUnavailable",
            GateUnknown::UnknownInstrument => "UnknownInstrument",
            GateUnknown::LedgerUnavailable => "LedgerUnavailable",
            GateUnknown::NoSize => "NoSize",
            GateUnknown::BadSize => "BadSize",
            GateUnknown::AccountUnavailable => "AccountUnavailable",
            GateUnknown::NoPrice => "NoPrice",
            GateUnknown::StalePrice => "StalePrice",
        }
    }
}

/// What the gate concluded about one order.
#[derive(Debug, Clone, PartialEq)]
pub enum GateOutcome {
    /// A priced answer: `verdict` is always `WithinBudget` or `Breach` (see
    /// [`GateOutcome::priced`]).
    Verdict {
        verdict: GapVerdict,
        price: Decimal,
        source: PriceSource,
        /// The order shrinks the position without flipping it ([`reduces`]).
        /// A `Breach` that reduces is allowed from every principal (`F-28`).
        reduces: bool,
        /// How the shares the order keeps were priced (`F-27`).
        held: HeldPrice,
    },
    /// Crypto trades continuously: no overnight gap. A final answer.
    NotApplicable,
    Unknown(GateUnknown),
}

impl GateOutcome {
    /// `overnight_gap::evaluate_exposure`'s answer for `priced`. Its `NotApplicable` and
    /// `Unknown`, which a Known statistic never yields, keep their own
    /// variants, so a `Verdict` always carries money.
    pub fn priced(verdict: GapVerdict, priced: PricedPosition, reduces: bool) -> Self {
        match verdict {
            GapVerdict::NotApplicable => GateOutcome::NotApplicable,
            GapVerdict::Unknown(r) => GateOutcome::Unknown(GateUnknown::Stat(r)),
            v => GateOutcome::Verdict {
                verdict: v,
                price: priced.price,
                source: priced.source,
                reduces,
                held: priced.held,
            },
        }
    }
}

/// Does an order that takes the net position from `current` to `after`
/// REDUCE it (`F-28`)? Only when it shrinks the position on the side it is
/// already on, or flattens it.
///
/// `evaluate` judges the remainder, so a sell that trims an over-budget long
/// to a smaller over-budget long is still a `Breach`. Refusing it would keep
/// the LARGER position, the opposite of what the gate is for, so `place`
/// allows and counts it. A flip is not a reduction: long 100, sell 300 opens
/// a short of 200 on the other tail, and is judged like any entry. Nor is an
/// order from flat.
pub fn reduces(current: Decimal, after: Decimal) -> bool {
    !current.is_zero()
        && (after.is_zero() || after.is_sign_negative() == current.is_sign_negative())
        && after.abs() < current.abs()
}

/// The two parts of the position an order leaves behind (`F-27`), as
/// magnitudes: `(kept, new)`. `kept` is the shares already held that the
/// order leaves in place; `new` is the order's own shares in the result.
///
/// Adding on the held side keeps everything held; a reduction keeps what
/// remains and adds nothing; a flip keeps nothing (the result is all the
/// order's, on the other side); from flat, everything is new.
pub fn split_position(current: Decimal, after: Decimal) -> (Decimal, Decimal) {
    let same_side = current.is_zero()
        || after.is_zero()
        || after.is_sign_negative() == current.is_sign_negative();
    let kept = if same_side {
        current.abs().min(after.abs())
    } else {
        Decimal::ZERO
    };
    (kept, after.abs() - kept)
}

/// How the shares an order keeps were priced (`F-27`).
#[derive(Debug, Clone, PartialEq)]
pub enum HeldPrice {
    /// Nothing held is kept, or it is worth exactly the order's price (a
    /// market order priced from the same quote or bar).
    AsOrder,
    /// At the market, apart from the order's own limit or stop.
    Market {
        qty: Decimal,
        price: Decimal,
        source: PriceSource,
    },
    /// No current market price: valued at the order's price, as before
    /// `F-27`. Degraded, not skipped: the gate still judges the order, and
    /// `submit::http` counts it.
    Unpriced { qty: Decimal },
}

impl HeldPrice {
    /// The clause the refusal and the log add after the order's price, or
    /// nothing when the held part was priced as the order is.
    pub fn describe(&self) -> String {
        match self {
            HeldPrice::AsOrder => String::new(),
            HeldPrice::Market { qty, price, source } => {
                format!("; the {qty} held at {price} ({})", source.as_str())
            }
            HeldPrice::Unpriced { qty } => {
                format!("; the {qty} held at the order's price (no current market price)")
            }
        }
    }
}

/// The market's price for shares already held: the quote's higher side
/// when it is two-sided and current, else a current bar's close. Never the
/// order's limit, and never raised to its stop: those are what the ORDER
/// pays, not what the position is worth.
pub fn held_price(
    quote: Option<&Touch>,
    bar: Option<(Decimal, i64)>,
    now_ns: i64,
) -> Option<(Decimal, PriceSource)> {
    if let Some(t) = quote.filter(|t| two_sided(t) && bar_price_is_current(t.ts_ns, now_ns)) {
        return Some((t.bid.max(t.ask), PriceSource::Quote));
    }
    bar.filter(|(close, ts)| *close > Decimal::ZERO && bar_price_is_current(*ts, now_ns))
        .map(|(close, _)| (close, PriceSource::Bar))
}

/// A position priced for the gap verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct PricedPosition {
    /// The order's own price ([`gap_price`]) and its source.
    pub price: Decimal,
    pub source: PriceSource,
    pub held: HeldPrice,
    /// The resulting position's absolute value: kept shares at their price,
    /// the order's own at the order's. Saturating (#92).
    pub exposure: Decimal,
}

/// Value the position `req` leaves behind (`F-27`): see the module doc.
/// The order's price is [`gap_price`]'s, so an order the gate could not
/// price is still the same [`GateUnknown`].
pub fn price_position(
    req: &OrderRequest,
    current: Decimal,
    after: Decimal,
    quote: Option<&Touch>,
    bar: Option<(Decimal, i64)>,
    now_ns: i64,
) -> Result<PricedPosition, GateUnknown> {
    let (price, source) = gap_price(req, quote, bar, now_ns)?;
    let (kept, new) = split_position(current, after);
    let (held, held_px) = if kept.is_zero() {
        (HeldPrice::AsOrder, price)
    } else {
        match held_price(quote, bar, now_ns) {
            Some((p, s)) if p == price && s == source => (HeldPrice::AsOrder, price),
            Some((p, s)) => (
                HeldPrice::Market {
                    qty: kept,
                    price: p,
                    source: s,
                },
                p,
            ),
            None => (HeldPrice::Unpriced { qty: kept }, price),
        }
    };
    let exposure = kept
        .saturating_mul(held_px)
        .saturating_add(new.saturating_mul(price));
    Ok(PricedPosition {
        price,
        source,
        held,
        exposure,
    })
}

/// How an order is sized for the gate (`F-29`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderSize {
    /// Shares, as sent.
    Qty(Decimal),
    /// Dollars: its shares are `notional / price`, at the gate's own price
    /// ([`shares`]), so it is projected only once priced.
    Notional(Decimal),
}

/// The order's size, parsed exactly: its `qty` when it has one, else its
/// `notional`. Absent (or empty, which the risk engine reads as absent) on
/// both is [`GateUnknown::NoSize`]; anything but a positive decimal is
/// [`GateUnknown::BadSize`]. Both sent is the risk engine's to refuse; the
/// quantity is the one judged here.
pub fn order_size(req: &OrderRequest) -> Result<OrderSize, GateUnknown> {
    let parse = |raw: &str| match Decimal::from_str_exact(raw.trim()) {
        Ok(v) if v > Decimal::ZERO => Ok(v),
        _ => Err(GateUnknown::BadSize),
    };
    match (req.qty.as_deref(), req.notional.as_deref()) {
        (Some(q), _) if !q.is_empty() => parse(q).map(OrderSize::Qty),
        (_, Some(n)) if !n.is_empty() => parse(n).map(OrderSize::Notional),
        _ => Err(GateUnknown::NoSize),
    }
}

/// The shares `size` comes to at the order's own `price` ([`gap_price`],
/// always above zero). A notional saturates rather than fail on a price too
/// small to divide by, which `evaluate` reads as a breach (#92).
pub fn shares(size: OrderSize, price: Decimal) -> Decimal {
    match size {
        OrderSize::Qty(q) => q,
        OrderSize::Notional(n) => n.checked_div(price).unwrap_or(Decimal::MAX),
    }
}

/// How the refusal and the log name the order's size: its quantity, or its
/// dollars (`$20000`).
pub fn size_label(req: &OrderRequest) -> String {
    match order_size(req) {
        Ok(OrderSize::Qty(_)) | Err(_) => req.qty.clone().unwrap_or_else(|| "?".into()),
        Ok(OrderSize::Notional(_)) => format!("${}", req.notional.as_deref().unwrap_or("?")),
    }
}

/// The net position the order would leave behind: `current` plus `qty`
/// shares, signed by the order's side (a sell subtracts). The RESULTING
/// position, not the order, is what carries gap risk overnight. Saturating,
/// never `+`: the size is unbounded until the risk engine runs, after this
/// (#92), and `evaluate` reads a saturated position as a breach.
pub fn net_after(current: Decimal, req: &OrderRequest, qty: Decimal) -> Decimal {
    let signed = if req.side.eq_ignore_ascii_case("sell") {
        -qty
    } else {
        qty
    };
    current.saturating_add(signed)
}

fn positive(p: Option<&str>) -> Option<Decimal> {
    p.and_then(|p| Decimal::from_str_exact(p.trim()).ok())
        .filter(|p| *p > Decimal::ZERO)
}

/// The order's own limit, when it is above zero. It wins over any market
/// price: it is what the order will pay at worst (a converted extended-hours
/// entry is priced at the limit it is sent with).
pub fn limit_price(req: &OrderRequest) -> Option<Decimal> {
    positive(req.limit_price.as_deref())
}

/// A stop order fills at or through its trigger, so a market-derived price
/// is raised to it. Its limit (a stop-limit) already won in [`gap_price`].
fn raised_to_stop(req: &OrderRequest, price: Decimal) -> Decimal {
    let stop = matches!(req.order_type.as_str(), "stop" | "stop_limit")
        .then(|| positive(req.stop_price.as_deref()))
        .flatten();
    stop.map_or(price, |s| s.max(price))
}

fn two_sided(t: &Touch) -> bool {
    t.bid > Decimal::ZERO && t.ask > Decimal::ZERO
}

/// The quote's price, when it can price the order: two-sided and current.
/// The higher side (a crossed book's bid), raised to a stop's trigger.
pub fn quote_price(req: &OrderRequest, quote: Option<&Touch>, now_ns: i64) -> Option<Decimal> {
    quote
        .filter(|t| two_sided(t) && bar_price_is_current(t.ts_ns, now_ns))
        .map(|t| raised_to_stop(req, t.bid.max(t.ask)))
}

/// The stored close's price, when it can price the order: above zero and
/// current. `bar` is `(close, ts_open_ns)`.
pub fn bar_price(req: &OrderRequest, bar: Option<(Decimal, i64)>, now_ns: i64) -> Option<Decimal> {
    bar.filter(|(close, ts)| *close > Decimal::ZERO && bar_price_is_current(*ts, now_ns))
        .map(|(close, _)| raised_to_stop(req, close))
}

/// The price the gate judges an order at, and where it came from: the
/// order's limit, else a current two-sided quote, else a current bar (see
/// the module doc). `quote` and `bar` are whatever the caller read; the
/// orchestration reads each only when the one before it cannot price.
pub fn gap_price(
    req: &OrderRequest,
    quote: Option<&Touch>,
    bar: Option<(Decimal, i64)>,
    now_ns: i64,
) -> Result<(Decimal, PriceSource), GateUnknown> {
    if let Some(p) = limit_price(req) {
        return Ok((p, PriceSource::Limit));
    }
    if let Some(p) = quote_price(req, quote, now_ns) {
        return Ok((p, PriceSource::Quote));
    }
    if let Some(p) = bar_price(req, bar, now_ns) {
        return Ok((p, PriceSource::Bar));
    }
    // Neither priced it. A two-sided quote or a positive close that still
    // failed was old; anything else was never a price at all.
    let old_quote = quote.is_some_and(two_sided);
    let old_bar = bar.is_some_and(|(close, _)| close > Decimal::ZERO);
    Err(if old_quote || old_bar {
        GateUnknown::StalePrice
    } else {
        GateUnknown::NoPrice
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    /// New York wall time on 2026-01-`day`. 2026-01-14 is a Wednesday and
    /// 2026-01-16 a Friday.
    fn et_ns(day: u32, h: u32, m: u32) -> i64 {
        use chrono::TimeZone;
        chrono_tz::America::New_York
            .with_ymd_and_hms(2026, 1, day, h, m, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    /// The bot's regular-hours entry body (`bot-runtime/src/sink.rs`): a
    /// market OTO sized by quantity.
    fn market_buy(qty: &str) -> OrderRequest {
        OrderRequest {
            instrument_id: "SOXL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            order_class: "oto".into(),
            qty: Some(qty.into()),
            time_in_force: "day".into(),
            ..Default::default()
        }
    }

    fn touch(bid: &str, ask: &str, ts_ns: i64) -> Touch {
        Touch {
            bid: d(bid),
            ask: d(ask),
            ts_ns,
        }
    }

    /// Wednesday 11:00, inside the regular session.
    fn now() -> i64 {
        et_ns(14, 11, 0)
    }

    #[test]
    fn a_limit_wins_and_a_zero_limit_is_ignored() {
        let mut req = market_buy("10");
        req.order_type = "limit".into();
        req.limit_price = Some("100.5".into());
        let q = touch("105.9", "106.1", now());
        assert_eq!(
            gap_price(&req, Some(&q), None, now()),
            Ok((d("100.5"), PriceSource::Limit))
        );
        req.limit_price = Some("0".into());
        assert_eq!(
            gap_price(&req, Some(&q), None, now()),
            Ok((d("106.1"), PriceSource::Quote)),
            "a zero limit is no price"
        );
    }

    /// The gap loss grows with the price: the higher side, never the mid.
    #[test]
    fn a_current_quote_prices_at_its_higher_side_even_crossed() {
        let req = market_buy("10");
        let q = touch("105.9", "106.1", now());
        assert_eq!(
            gap_price(&req, Some(&q), None, now()),
            Ok((d("106.1"), PriceSource::Quote))
        );
        let crossed = touch("106.3", "106.1", now());
        assert_eq!(
            gap_price(&req, Some(&crossed), None, now()),
            Ok((d("106.3"), PriceSource::Quote))
        );
        // A sell (a short entry) is priced the same way: the upside tail
        // costs more at the higher price too.
        let mut sell = market_buy("10");
        sell.side = "sell".into();
        assert_eq!(
            gap_price(&sell, Some(&q), None, now()),
            Ok((d("106.1"), PriceSource::Quote))
        );
    }

    #[test]
    fn a_quote_with_a_zero_side_falls_to_the_bar() {
        let req = market_buy("10");
        let bar = Some((d("106"), et_ns(14, 10, 55)));
        for q in [touch("0", "106.1", now()), touch("105.9", "0", now())] {
            assert_eq!(
                gap_price(&req, Some(&q), bar, now()),
                Ok((d("106"), PriceSource::Bar)),
                "{q:?}"
            );
            assert_eq!(
                gap_price(&req, Some(&q), None, now()),
                Err(GateUnknown::NoPrice),
                "a one-sided quote was never a price: {q:?}"
            );
        }
    }

    /// Current means at most 30 minutes of regular trading missed
    /// (`gap_check::bar_price_is_current`), for a quote as for a bar.
    #[test]
    fn a_stale_quote_falls_to_the_bar_and_a_weekend_quote_is_current() {
        let req = market_buy("10");
        // Wednesday 10:00 at 11:00: an hour of the session missed.
        let stale = touch("105.9", "106.1", et_ns(14, 10, 0));
        let bar = Some((d("106"), et_ns(14, 10, 50)));
        assert_eq!(
            gap_price(&req, Some(&stale), bar, now()),
            Ok((d("106"), PriceSource::Bar))
        );
        // Friday's 16:00 quote on Saturday has missed no regular trading.
        let friday = touch("105.9", "106.1", et_ns(16, 16, 0));
        assert_eq!(
            gap_price(&req, Some(&friday), None, et_ns(17, 12, 0)),
            Ok((d("106.1"), PriceSource::Quote))
        );
    }

    #[test]
    fn a_stale_bar_is_stale_price_and_nothing_is_no_price() {
        let req = market_buy("10");
        let old_bar = Some((d("106"), et_ns(14, 10, 0)));
        assert_eq!(
            gap_price(&req, None, old_bar, now()),
            Err(GateUnknown::StalePrice)
        );
        let old_quote = touch("105.9", "106.1", et_ns(14, 10, 0));
        assert_eq!(
            gap_price(&req, Some(&old_quote), None, now()),
            Err(GateUnknown::StalePrice)
        );
        assert_eq!(
            gap_price(&req, None, None, now()),
            Err(GateUnknown::NoPrice)
        );
        // A zero close is no price either.
        assert_eq!(
            gap_price(&req, None, Some((Decimal::ZERO, now())), now()),
            Err(GateUnknown::NoPrice)
        );
    }

    /// A buy stop fills at or through its trigger, above the market.
    #[test]
    fn a_stop_order_is_raised_to_its_trigger() {
        let mut req = market_buy("10");
        req.order_type = "stop".into();
        req.stop_price = Some("110".into());
        let q = touch("105.9", "106.1", now());
        assert_eq!(
            gap_price(&req, Some(&q), None, now()),
            Ok((d("110"), PriceSource::Quote))
        );
        assert_eq!(
            gap_price(&req, None, Some((d("106"), now())), now()),
            Ok((d("110"), PriceSource::Bar))
        );
        // A sell stop below the market keeps the higher quote side.
        req.side = "sell".into();
        req.stop_price = Some("100".into());
        assert_eq!(
            gap_price(&req, Some(&q), None, now()),
            Ok((d("106.1"), PriceSource::Quote))
        );
        // Only a stop order's trigger counts: a market order's stray
        // stop_price is not a fill price.
        let mut market = market_buy("10");
        market.stop_price = Some("110".into());
        assert_eq!(
            gap_price(&market, Some(&q), None, now()),
            Ok((d("106.1"), PriceSource::Quote))
        );
    }

    fn notional_buy(dollars: &str) -> OrderRequest {
        OrderRequest {
            qty: None,
            notional: Some(dollars.into()),
            ..market_buy("1")
        }
    }

    #[test]
    fn the_position_is_projected_from_the_signed_quantity() {
        assert_eq!(net_after(d("5"), &market_buy("10"), d("10")), d("15"));
        let mut sell = market_buy("10");
        sell.side = "sell".into();
        assert_eq!(net_after(d("5"), &sell, d("10")), d("-5"));
        // #92: unbounded until the risk engine runs, so it saturates.
        assert_eq!(
            net_after(Decimal::MAX, &market_buy("10"), d("10")),
            Decimal::MAX
        );
    }

    /// `F-29`: a dollar-sized order is sized, not skipped.
    #[test]
    fn an_order_is_sized_by_its_quantity_else_its_notional() {
        assert_eq!(order_size(&market_buy("10")), Ok(OrderSize::Qty(d("10"))));
        assert_eq!(
            order_size(&notional_buy("20000")),
            Ok(OrderSize::Notional(d("20000")))
        );
        // A quantity wins; an empty one reads as absent, as the risk
        // engine reads it.
        let both = OrderRequest {
            qty: Some("3".into()),
            ..notional_buy("20000")
        };
        assert_eq!(order_size(&both), Ok(OrderSize::Qty(d("3"))));
        let empty_qty = OrderRequest {
            qty: Some(String::new()),
            ..notional_buy("20000")
        };
        assert_eq!(order_size(&empty_qty), Ok(OrderSize::Notional(d("20000"))));
        // Neither size.
        let neither = OrderRequest {
            notional: Some(String::new()),
            ..empty_qty.clone()
        };
        assert_eq!(order_size(&neither), Err(GateUnknown::NoSize));
        for bad in ["ten", "-3", "0", "1e3"] {
            assert_eq!(
                order_size(&market_buy(bad)),
                Err(GateUnknown::BadSize),
                "qty {bad}"
            );
            assert_eq!(
                order_size(&notional_buy(bad)),
                Err(GateUnknown::BadSize),
                "notional {bad}"
            );
        }
    }

    #[test]
    fn a_notional_comes_to_its_dollars_over_the_price() {
        assert_eq!(shares(OrderSize::Qty(d("10")), d("106.1")), d("10"));
        assert_eq!(
            shares(OrderSize::Notional(d("21220")), d("106.1")),
            d("200")
        );
        // Too small a price to divide by saturates, as #92 reads it.
        assert_eq!(
            shares(OrderSize::Notional(Decimal::MAX), d("0.0000001")),
            Decimal::MAX
        );
        assert_eq!(size_label(&market_buy("10")), "10");
        assert_eq!(size_label(&notional_buy("20000")), "$20000");
    }

    proptest! {
        /// From flat, a notional order's own exposure is its notional, at
        /// whatever price the gate read: the dollars it buys are what it
        /// carries overnight (to Decimal's last digit).
        #[test]
        fn a_notional_buys_its_dollars_of_exposure(
            cents in 1u64..10_000_000_000,
            price_cents in 1u64..100_000_000,
        ) {
            let notional = Decimal::new(cents as i64, 2);
            let price = Decimal::new(price_cents as i64, 2);
            let req = notional_buy(&notional.to_string());
            let size = order_size(&req).unwrap();
            let after = net_after(Decimal::ZERO, &req, shares(size, price));
            let exposure = after * price;
            prop_assert!(
                (exposure - notional).abs() <= Decimal::new(1, 12),
                "{notional} at {price} came to {exposure}"
            );
        }
    }

    /// The statistic's labels are the bytes the counter carried before
    /// `F-22`, when it was `format!("{reason:?}")`.
    #[test]
    fn the_statistic_labels_are_unchanged() {
        for r in [
            UnknownReason::NoRow,
            UnknownReason::TooFewSamples,
            UnknownReason::Stale,
        ] {
            assert_eq!(GateUnknown::Stat(r).label(), format!("{r:?}"));
        }
        assert_eq!(GateUnknown::NoSize.label(), "NoSize");
        assert_eq!(GateUnknown::StalePrice.label(), "StalePrice");
    }

    #[test]
    fn a_verdict_always_carries_money() {
        use crate::risk::overnight_gap::{GapBudget, GapTail};
        let b = GapBudget {
            worst_case: d("2"),
            budget: d("1"),
            tail: GapTail::Downside,
        };
        let at = |p: &str, source| PricedPosition {
            price: d(p),
            source,
            held: HeldPrice::AsOrder,
            exposure: d(p),
        };
        assert!(matches!(
            GateOutcome::priced(GapVerdict::Breach(b), at("106", PriceSource::Quote), true),
            GateOutcome::Verdict {
                source: PriceSource::Quote,
                reduces: true,
                held: HeldPrice::AsOrder,
                ..
            }
        ));
        assert_eq!(
            GateOutcome::priced(GapVerdict::NotApplicable, at("1", PriceSource::Bar), false),
            GateOutcome::NotApplicable
        );
        assert_eq!(
            GateOutcome::priced(
                GapVerdict::Unknown(UnknownReason::Stale),
                at("1", PriceSource::Bar),
                false
            ),
            GateOutcome::Unknown(GateUnknown::Stat(UnknownReason::Stale))
        );
    }

    /// `F-28`: what counts as reducing a position.
    #[test]
    fn a_reduction_shrinks_the_position_on_its_own_side() {
        // Trims and flattens, long and short.
        assert!(reduces(d("150"), d("130")));
        assert!(reduces(d("150"), Decimal::ZERO));
        assert!(reduces(d("-150"), d("-130")));
        assert!(reduces(d("-150"), Decimal::ZERO));
        assert!(reduces(d("0.5"), d("0.25")), "a fractional trim");
        // A flip opens the other side, whatever its size.
        assert!(!reduces(d("150"), d("-170")));
        assert!(!reduces(d("150"), d("-10")));
        assert!(!reduces(d("-150"), d("10")));
        // Adding, and opening from flat.
        assert!(!reduces(d("150"), d("151")));
        assert!(!reduces(d("-150"), d("-151")));
        assert!(!reduces(Decimal::ZERO, d("10")));
        assert!(!reduces(Decimal::ZERO, d("-10")));
        // An order changes the position; an unchanged one reduces nothing.
        assert!(!reduces(d("150"), d("150")));
    }

    proptest! {
        /// Whatever the book and the order, a quote never prices a market
        /// entry below its mid: the gap loss grows with the price.
        #[test]
        fn the_price_is_never_below_the_mid(
            bid in 1i64..10_000_000,
            ask in 1i64..10_000_000,
            stop in proptest::option::of(1i64..10_000_000),
            sell in any::<bool>(),
            age_secs in 0i64..1_800,
        ) {
            let mut req = market_buy("10");
            if sell {
                req.side = "sell".into();
            }
            if let Some(s) = stop {
                req.order_type = "stop".into();
                req.stop_price = Some(Decimal::new(s, 2).to_string());
            }
            let (bid, ask) = (Decimal::new(bid, 2), Decimal::new(ask, 2));
            let q = Touch { bid, ask, ts_ns: now() - age_secs * 1_000_000_000 };
            let (price, source) = gap_price(&req, Some(&q), None, now()).unwrap();
            prop_assert_eq!(source, PriceSource::Quote);
            prop_assert!(price >= (bid + ask) / Decimal::from(2));
            prop_assert!(price >= bid.max(ask));
        }

        /// `F-28`: a reduction never grows the position or flips it; an order
        /// on the position's own side, or from flat, is never one; and an
        /// opposite-side order no larger than the position always is.
        #[test]
        fn a_reduction_never_grows_or_flips_the_position(
            current in -1_000_000i64..1_000_000,
            qty in 1i64..2_000_000,
            sell in any::<bool>(),
        ) {
            let (current, size) = (Decimal::new(current, 2), Decimal::new(qty, 2));
            let mut req = market_buy(&size.to_string());
            if sell {
                req.side = "sell".into();
            }
            let after = net_after(current, &req, size);
            let r = reduces(current, after);
            if r {
                prop_assert!(after.abs() < current.abs());
                prop_assert!(after * current >= Decimal::ZERO, "never flips");
            }
            let same_side = (current > Decimal::ZERO && !sell) || (current < Decimal::ZERO && sell);
            if current.is_zero() || same_side {
                prop_assert!(!r);
            } else if size <= current.abs() {
                prop_assert!(r);
            }
        }

        /// `F-27`: the two parts always make up the whole result, and a
        /// market order (one price for both parts) is valued exactly as
        /// before: the whole result at that price.
        #[test]
        fn the_parts_make_up_the_result_and_a_market_order_is_unchanged(
            current in -1_000_000i64..1_000_000,
            qty in 1i64..2_000_000,
            sell in any::<bool>(),
            ask_cents in 100i64..100_000,
        ) {
            let (current, size) = (Decimal::new(current, 2), Decimal::new(qty, 2));
            let mut req = market_buy(&size.to_string());
            if sell {
                req.side = "sell".into();
            }
            let after = net_after(current, &req, size);
            let (kept, new) = split_position(current, after);
            prop_assert_eq!(kept + new, after.abs());
            prop_assert!(kept <= current.abs());
            let ask = Decimal::new(ask_cents, 2);
            let q = Touch { bid: ask - Decimal::new(1, 2), ask, ts_ns: now() };
            let p = price_position(&req, current, after, Some(&q), None, now()).unwrap();
            prop_assert_eq!(p.held, HeldPrice::AsOrder);
            prop_assert_eq!(p.exposure, after.abs() * ask);
        }
    }

    /// `F-27`: which shares an order keeps, and which are its own.
    #[test]
    fn the_result_splits_into_kept_and_new_shares() {
        // Adding on the held side keeps everything held.
        assert_eq!(split_position(d("100"), d("110")), (d("100"), d("10")));
        assert_eq!(split_position(d("-100"), d("-110")), (d("100"), d("10")));
        // A reduction keeps what remains and adds nothing.
        assert_eq!(split_position(d("100"), d("90")), (d("90"), d("0")));
        assert_eq!(split_position(d("100"), d("0")), (d("0"), d("0")));
        // A flip keeps nothing: the result is all the order's.
        assert_eq!(split_position(d("100"), d("-200")), (d("0"), d("200")));
        // From flat, everything is new.
        assert_eq!(split_position(d("0"), d("10")), (d("0"), d("10")));
    }

    fn limit_buy(qty: &str, px: &str) -> OrderRequest {
        OrderRequest {
            order_type: "limit".into(),
            order_class: String::new(),
            limit_price: Some(px.into()),
            ..market_buy(qty)
        }
    }

    /// `F-27`, the entry's own example: holding 100 SOXL at 106 and adding
    /// 10 at a limit of 50 was judged as 110 x 50 = 5,500. It is now
    /// 100 x 106.1 (the quote's higher side) + 10 x 50 = 11,110.
    #[test]
    fn a_deep_buy_limit_values_what_is_held_at_the_market() {
        let req = limit_buy("10", "50");
        let q = touch("105.9", "106.1", now());
        let p = price_position(&req, d("100"), d("110"), Some(&q), None, now()).unwrap();
        assert_eq!((p.price, p.source), (d("50"), PriceSource::Limit));
        assert_eq!(
            p.held,
            HeldPrice::Market {
                qty: d("100"),
                price: d("106.1"),
                source: PriceSource::Quote
            }
        );
        assert_eq!(p.exposure, d("11110.0"));
        assert_eq!(p.held.describe(), "; the 100 held at 106.1 (quote)");
    }

    /// A sell limit far over the market no longer inflates what remains:
    /// trimming 100 to 90 at a limit of 200 values the 90 at the market.
    #[test]
    fn a_far_sell_limit_values_what_remains_at_the_market() {
        let mut req = limit_buy("10", "200");
        req.side = "sell".into();
        let q = touch("105.9", "106.1", now());
        let p = price_position(&req, d("100"), d("90"), Some(&q), None, now()).unwrap();
        assert_eq!(p.exposure, d("9549.0"));
        // A flip's result is all the order's own: priced at its limit.
        let p = price_position(&req, d("100"), d("-200"), Some(&q), None, now()).unwrap();
        assert_eq!(
            (p.held.clone(), p.exposure),
            (HeldPrice::AsOrder, d("40000"))
        );
    }

    /// The held part reads the quote, else a current bar; with neither it
    /// is valued at the order's price, as before, and says so.
    #[test]
    fn held_shares_fall_back_to_the_bar_then_to_the_order_price() {
        let req = limit_buy("10", "50");
        let bar = Some((d("104"), now() - 60_000_000_000));
        let p = price_position(&req, d("100"), d("110"), None, bar, now()).unwrap();
        assert_eq!(
            p.held,
            HeldPrice::Market {
                qty: d("100"),
                price: d("104"),
                source: PriceSource::Bar
            }
        );
        assert_eq!(p.exposure, d("10900"));
        let stale = touch("105.9", "106.1", et_ns(9, 11, 0));
        let p = price_position(&req, d("100"), d("110"), Some(&stale), None, now()).unwrap();
        assert_eq!(p.held, HeldPrice::Unpriced { qty: d("100") });
        assert_eq!(p.exposure, d("5500"));
        assert!(p.held.describe().contains("no current market price"));
    }

    /// A stop's trigger prices the order's own shares, never what is held.
    #[test]
    fn a_stop_raises_only_the_orders_own_shares() {
        let req = OrderRequest {
            order_type: "stop".into(),
            stop_price: Some("120".into()),
            ..market_buy("10")
        };
        let q = touch("105.9", "106.1", now());
        let p = price_position(&req, d("100"), d("110"), Some(&q), None, now()).unwrap();
        assert_eq!((p.price, p.source), (d("120"), PriceSource::Quote));
        assert_eq!(p.exposure, d("11810.0"));
    }
}
