//! The validator suite. `evaluate` runs each validator, collecting every
//! violation (not fail-fast), and accepts iff none fire. Pure and **total** —
//! arbitrary/garbage input yields a `Reject`, never a panic (proptest enforces
//! this), so all money arithmetic is checked/saturating.

use std::str::FromStr;

use contracts::registry::Registry;
use rust_decimal::Decimal;

use crate::risk::context::MarketContext;
use crate::risk::decision::{Decision, Violation, ViolationCode};
use crate::risk::request::OrderRequest;

const ORDER_TYPES: [&str; 4] = ["market", "limit", "stop", "stop_limit"];

/// A parsed money field: absent (`None`/empty), present-but-invalid (unparseable
/// or non-positive), or a valid positive `Decimal`.
enum Money {
    Absent,
    Bad,
    Positive(Decimal),
}

fn money_str(s: &str) -> Money {
    if s.is_empty() {
        return Money::Absent;
    }
    match Decimal::from_str(s) {
        Ok(d) if d > Decimal::ZERO => Money::Positive(d),
        _ => Money::Bad,
    }
}

fn money(opt: &Option<String>) -> Money {
    match opt {
        None => Money::Absent,
        Some(s) => money_str(s),
    }
}

fn violation(code: ViolationCode, message: impl Into<String>) -> Violation {
    Violation {
        code,
        message: message.into(),
    }
}

fn is_bracket_class(class: &str) -> bool {
    matches!(class, "bracket" | "oco" | "otoco")
}

/// Validate a proposed order against the market snapshot and registry. Returns
/// `Accept` iff no validator fires.
pub fn evaluate(req: &OrderRequest, ctx: &MarketContext, registry: &Registry) -> Decision {
    let mut out = Vec::new();
    well_formed(req, registry, &mut out);
    bracket_legs(req, &mut out);
    if !req.is_emergency {
        marketability(req, ctx, &mut out);
        freshness(req, ctx, &mut out);
        size_limits(req, ctx, &mut out);
    }
    if out.is_empty() {
        Decision::Accept
    } else {
        Decision::Reject(out)
    }
}

/// Shape: known instrument, valid side/type, exactly-one positive size, and
/// price presence matching the order type.
fn well_formed(req: &OrderRequest, registry: &Registry, out: &mut Vec<Violation>) {
    if registry.get(&req.instrument_id).is_none() {
        out.push(violation(
            ViolationCode::UnknownInstrument,
            format!("unknown instrument_id {:?}", req.instrument_id),
        ));
    }
    if req.side != "buy" && req.side != "sell" {
        out.push(violation(
            ViolationCode::Malformed,
            format!("side must be buy/sell, got {:?}", req.side),
        ));
    }
    if !ORDER_TYPES.contains(&req.order_type.as_str()) {
        out.push(violation(
            ViolationCode::Malformed,
            format!("unknown order_type {:?}", req.order_type),
        ));
    }
    // Presence only — the specific value (day/gtc) and asset-class rules (crypto
    // GTC) are slice D. An order with no time-in-force is malformed.
    if req.time_in_force.is_empty() {
        out.push(violation(
            ViolationCode::Malformed,
            "time_in_force is required",
        ));
    }

    let qty = money(&req.qty);
    let notional = money(&req.notional);
    match (
        !matches!(qty, Money::Absent),
        !matches!(notional, Money::Absent),
    ) {
        (false, false) => out.push(violation(
            ViolationCode::BadSize,
            "exactly one of qty/notional required; got neither",
        )),
        (true, true) => out.push(violation(
            ViolationCode::BadSize,
            "exactly one of qty/notional required; got both",
        )),
        _ => {}
    }
    if matches!(qty, Money::Bad) {
        out.push(violation(
            ViolationCode::BadSize,
            "qty must be a positive decimal",
        ));
    }
    if matches!(notional, Money::Bad) {
        out.push(violation(
            ViolationCode::BadSize,
            "notional must be a positive decimal",
        ));
    }

    let has_limit = !matches!(money(&req.limit_price), Money::Absent);
    let has_stop = !matches!(money(&req.stop_price), Money::Absent);
    if matches!(money(&req.limit_price), Money::Bad) {
        out.push(violation(
            ViolationCode::Malformed,
            "limit_price must be a positive decimal",
        ));
    }
    if matches!(money(&req.stop_price), Money::Bad) {
        out.push(violation(
            ViolationCode::Malformed,
            "stop_price must be a positive decimal",
        ));
    }
    match req.order_type.as_str() {
        "limit" if !has_limit => out.push(violation(
            ViolationCode::MissingPrice,
            "limit order requires limit_price",
        )),
        "stop" if !has_stop => out.push(violation(
            ViolationCode::MissingPrice,
            "stop order requires stop_price",
        )),
        "stop_limit" => {
            if !has_limit {
                out.push(violation(
                    ViolationCode::MissingPrice,
                    "stop_limit requires limit_price",
                ));
            }
            if !has_stop {
                out.push(violation(
                    ViolationCode::MissingPrice,
                    "stop_limit requires stop_price",
                ));
            }
        }
        _ => {}
    }
}

/// Bracket legs: a take-profit limit and a stop-loss stop are required; the
/// stop-loss `limit_price` is OPTIONAL — `None` is a valid plain-stop leg and
/// must not be rejected (LESSONS §2, f60e356).
fn bracket_legs(req: &OrderRequest, out: &mut Vec<Violation>) {
    if !is_bracket_class(&req.order_class) {
        return;
    }
    match &req.take_profit {
        Some(tp) if matches!(money_str(&tp.limit_price), Money::Positive(_)) => {}
        Some(_) => out.push(violation(
            ViolationCode::BadBracketLeg,
            "take_profit.limit_price must be a positive decimal",
        )),
        None => out.push(violation(
            ViolationCode::BadBracketLeg,
            "bracket requires take_profit.limit_price",
        )),
    }
    match &req.stop_loss {
        Some(sl) => {
            if !matches!(money_str(&sl.stop_price), Money::Positive(_)) {
                out.push(violation(
                    ViolationCode::BadBracketLeg,
                    "stop_loss.stop_price must be a positive decimal",
                ));
            }
            // Optional limit: only invalid if present-and-not-positive. Absent is
            // a plain stop — no violation.
            if let Some(lp) = &sl.limit_price {
                if !matches!(money_str(lp), Money::Positive(_)) {
                    out.push(violation(
                        ViolationCode::BadBracketLeg,
                        "stop_loss.limit_price, when present, must be a positive decimal",
                    ));
                }
            }
        }
        None => out.push(violation(
            ViolationCode::BadBracketLeg,
            "bracket requires stop_loss.stop_price",
        )),
    }
}

/// Immediate-marketability: a plain `limit` whose price is already through the
/// touch is effectively a market order. Applies ONLY to plain `limit` orders —
/// market/stop/stop_limit and bracket children bypass (a stop-limit's limit only
/// binds after the stop triggers, so comparing it to the current touch is
/// meaningless — LESSONS §2). Skipped when the market is closed or no quote.
fn marketability(req: &OrderRequest, ctx: &MarketContext, out: &mut Vec<Violation>) {
    if req.order_type != "limit" || req.is_bracket_child || !ctx.market_open {
        return;
    }
    let (Some(quote), Money::Positive(limit)) = (ctx.quote.as_ref(), money(&req.limit_price))
    else {
        return;
    };
    let marketable = match req.side.as_str() {
        "buy" => limit >= quote.ask,
        "sell" => limit <= quote.bid,
        _ => false,
    };
    if marketable {
        out.push(violation(
            ViolationCode::Marketable,
            format!(
                "plain {} limit {} is immediately marketable vs touch {}/{}",
                req.side, limit, quote.bid, quote.ask
            ),
        ));
    }
}

/// Quote freshness during RTH. Skipped when the market is closed (the last quote
/// is an intentionally-stale prior close; rejecting on it would block all
/// pre-open queuing — LESSONS §2) and for bracket children.
fn freshness(req: &OrderRequest, ctx: &MarketContext, out: &mut Vec<Violation>) {
    if req.is_bracket_child || !ctx.market_open {
        return;
    }
    let Some(quote) = ctx.quote.as_ref() else {
        return;
    };
    // Clamp against feed/OMS clock skew: a future-dated quote (ts > now) is not
    // "negative age", it's simply not stale.
    let age = ctx.now_ns.saturating_sub(quote.ts_ns).max(0);
    if age > ctx.max_quote_age_ns {
        out.push(violation(
            ViolationCode::StaleQuote,
            format!("quote age {age}ns exceeds max {}ns", ctx.max_quote_age_ns),
        ));
    }
}

/// Reference price for notional estimation: the limit price, else the quote mid,
/// else the stop price. `None` when none is available.
fn reference_price(req: &OrderRequest, ctx: &MarketContext) -> Option<Decimal> {
    if let Money::Positive(limit) = money(&req.limit_price) {
        return Some(limit);
    }
    if let Some(quote) = ctx.quote.as_ref() {
        if let Some(sum) = quote.bid.checked_add(quote.ask) {
            return sum.checked_div(Decimal::from(2));
        }
    }
    if let Money::Positive(stop) = money(&req.stop_price) {
        return Some(stop);
    }
    None
}

/// Notional and quantity caps. Notional is `notional` if given, else
/// `qty × reference_price`. All arithmetic is checked — an overflowing estimate
/// is itself an `ExceedsNotional` (never a panic).
///
/// Fails **closed**: a positively-sized order that we could neither notional-cap
/// (no reference price to estimate it) nor qty-cap (`max_qty` unset) is rejected
/// as `UnpricedSize` rather than silently passed — a money gate must not accept
/// an order whose size it cannot bound.
fn size_limits(req: &OrderRequest, ctx: &MarketContext, out: &mut Vec<Violation>) {
    let qty = money(&req.qty);
    let notional = money(&req.notional);
    let has_size = matches!(qty, Money::Positive(_)) || matches!(notional, Money::Positive(_));

    // Did we manage to apply *some* size cap? Starts false; any enforcement
    // (notional check, overflow reject, or qty check) sets it.
    let mut size_enforced = false;

    let estimated = match &notional {
        Money::Positive(n) => Some(*n),
        _ => match &qty {
            Money::Positive(q) => match reference_price(req, ctx) {
                Some(px) => match q.checked_mul(px) {
                    Some(product) => Some(product),
                    None => {
                        out.push(violation(
                            ViolationCode::ExceedsNotional,
                            "estimated notional overflows",
                        ));
                        size_enforced = true;
                        None
                    }
                },
                None => None,
            },
            _ => None,
        },
    };
    if let Some(estimated) = estimated {
        size_enforced = true;
        if estimated > ctx.limits.max_notional {
            out.push(violation(
                ViolationCode::ExceedsNotional,
                format!(
                    "estimated notional {estimated} exceeds max {}",
                    ctx.limits.max_notional
                ),
            ));
        }
    }
    if let (Money::Positive(qty), Some(max_qty)) = (&qty, ctx.limits.max_qty) {
        size_enforced = true;
        if *qty > max_qty {
            out.push(violation(
                ViolationCode::ExceedsQty,
                format!("qty {qty} exceeds max {max_qty}"),
            ));
        }
    }

    if has_size && !size_enforced {
        out.push(violation(
            ViolationCode::UnpricedSize,
            "cannot verify order size: no reference price to bound notional and no qty cap set",
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::context::{RiskLimits, Touch};
    use crate::risk::request::{StopLoss, TakeProfit};

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    fn ctx() -> MarketContext {
        MarketContext {
            quote: Some(Touch {
                bid: Decimal::from(100),
                ask: Decimal::from(101),
                ts_ns: 1_000,
            }),
            market_open: true,
            now_ns: 1_500,
            limits: RiskLimits {
                max_notional: Decimal::from(1_000_000),
                max_qty: Some(Decimal::from(10_000)),
            },
            max_quote_age_ns: 1_000,
        }
    }

    fn market_buy() -> OrderRequest {
        OrderRequest {
            instrument_id: "AAPL.US".to_string(),
            side: "buy".to_string(),
            order_type: "market".to_string(),
            qty: Some("10".to_string()),
            time_in_force: "day".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_well_formed_market_buy_in_limits_accepts() {
        assert_eq!(
            evaluate(&market_buy(), &ctx(), &registry()),
            Decision::Accept
        );
    }

    #[test]
    fn unknown_instrument_is_rejected() {
        let mut req = market_buy();
        req.instrument_id = "NOPE.US".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::UnknownInstrument));
    }

    #[test]
    fn neither_or_both_size_is_rejected() {
        let mut neither = market_buy();
        neither.qty = None;
        assert!(evaluate(&neither, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadSize));

        let mut both = market_buy();
        both.notional = Some("100".to_string());
        assert!(evaluate(&both, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadSize));
    }

    #[test]
    fn limit_order_without_limit_price_is_rejected() {
        let mut req = market_buy();
        req.order_type = "limit".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::MissingPrice));
    }

    // LESSONS §2: a plain-stop bracket leg (stop_loss with a null limit) must be
    // accepted, never crash or reject.
    #[test]
    fn bracket_with_null_stop_loss_limit_is_a_valid_plain_stop() {
        let mut req = market_buy();
        req.order_class = "bracket".to_string();
        req.take_profit = Some(TakeProfit {
            limit_price: "120".to_string(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(),
            limit_price: None,
        });
        let decision = evaluate(&req, &ctx(), &registry());
        assert!(
            !decision.codes().contains(&ViolationCode::BadBracketLeg),
            "null stop-loss limit is a valid plain stop: {decision:?}"
        );
        assert_eq!(decision, Decision::Accept);
    }

    // Task 9 fix 1: bot-runtime's sink.rs emits order_class "oto" (stop-loss
    // leg only, no take-profit) for a signal_based Enter with no configured
    // take_profit_pct — the common stop-only Enter and a principle-#6
    // protection path. "oto" is deliberately absent from `is_bracket_class`,
    // so `bracket_legs` must pass it through untouched even with a stop_loss
    // leg present and no take_profit at all. This guards against someone
    // later adding "oto" to `is_bracket_class`, which would make
    // `bracket_legs` demand a take-profit leg and reject this request.
    #[test]
    fn oto_stop_only_enter_is_not_rejected_by_bracket_validation() {
        let mut req = market_buy();
        req.order_class = "oto".to_string();
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(),
            limit_price: None,
        });
        // take_profit deliberately left None: this is the stop-only path.
        let decision = evaluate(&req, &ctx(), &registry());
        assert!(
            !decision.codes().contains(&ViolationCode::BadBracketLeg),
            "oto stop-only Enter must not be rejected for a bracket/order_class reason: {decision:?}"
        );
        assert_eq!(decision, Decision::Accept);
    }

    #[test]
    fn bracket_missing_take_profit_is_rejected() {
        let mut req = market_buy();
        req.order_class = "bracket".to_string();
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(),
            limit_price: None,
        });
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
    }

    // LESSONS §2: marketability applies only to plain limit orders.
    #[test]
    fn plain_limit_through_the_touch_is_marketable() {
        let mut req = market_buy();
        req.order_type = "limit".to_string();
        req.limit_price = Some("101".to_string()); // buy limit >= ask(101)
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Marketable));
    }

    #[test]
    fn stop_limit_through_the_touch_is_not_marketable() {
        let mut req = market_buy();
        req.order_type = "stop_limit".to_string();
        req.limit_price = Some("101".to_string()); // through the touch, but ok
        req.stop_price = Some("102".to_string());
        assert!(!evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Marketable));
    }

    #[test]
    fn resting_limit_below_the_touch_is_accepted() {
        let mut req = market_buy();
        req.order_type = "limit".to_string();
        req.limit_price = Some("99".to_string()); // buy limit < ask
        assert_eq!(evaluate(&req, &ctx(), &registry()), Decision::Accept);
    }

    // LESSONS §2: skip freshness during full closure; reject when open.
    #[test]
    fn stale_quote_rejects_when_open_but_skips_when_closed() {
        let mut context = ctx();
        context.now_ns = 100_000; // quote ts_ns=1000, age 99000 > max 1000
        let req = market_buy();
        assert!(evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::StaleQuote));

        context.market_open = false;
        assert!(!evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::StaleQuote));
    }

    #[test]
    fn oversized_notional_is_rejected() {
        let mut req = market_buy();
        req.qty = None;
        req.notional = Some("2000000".to_string()); // > max 1_000_000
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExceedsNotional));
    }

    #[test]
    fn oversized_qty_is_rejected() {
        let mut req = market_buy();
        req.qty = Some("20000".to_string()); // > max_qty 10_000
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExceedsQty));
    }

    #[test]
    fn missing_time_in_force_is_rejected() {
        let mut req = market_buy();
        req.time_in_force = String::new();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Malformed));
    }

    // A qty market order with no cached quote and no qty cap can't be size-bounded
    // — the money gate must fail closed, not silently accept an unbounded order.
    #[test]
    fn unpriceable_qty_order_without_a_qty_cap_fails_closed() {
        let mut context = ctx();
        context.quote = None; // no reference price for a market order
        context.limits.max_qty = None; // operator relies only on max_notional
        let req = market_buy(); // qty=10, market, no limit/stop price
        assert!(evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::UnpricedSize));
    }

    #[test]
    fn unpriceable_qty_order_is_still_bounded_by_a_qty_cap() {
        let mut context = ctx();
        context.quote = None;
        // max_qty is Some(10_000) from ctx() — the qty cap is the backstop.
        let req = market_buy(); // qty=10, within cap
        let codes = evaluate(&req, &context, &registry()).codes();
        assert!(!codes.contains(&ViolationCode::UnpricedSize));
        assert_eq!(evaluate(&req, &context, &registry()), Decision::Accept);
    }

    fn oversized_emergency_close() -> OrderRequest {
        OrderRequest {
            instrument_id: "AAPL.US".to_string(),
            side: "sell".to_string(),
            order_type: "limit".to_string(),
            qty: Some("50000".to_string()), // exceeds max_qty 10_000
            limit_price: Some("50".to_string()), // <= bid(100): marketable sell
            time_in_force: "day".to_string(),
            ..Default::default()
        }
    }

    // The three risk relaxations an emergency close needs: a marketable limit
    // sell, a stale quote, and an oversized qty must all be skipped together.
    #[test]
    fn emergency_flag_bypasses_marketability_freshness_and_size_but_not_shape() {
        let mut context = ctx();
        context.now_ns = 100_000; // stale vs quote ts_ns=1000, max age 1000
        let req = oversized_emergency_close();

        let normal = evaluate(&req, &context, &registry());
        assert!(normal.codes().contains(&ViolationCode::Marketable));
        assert!(normal.codes().contains(&ViolationCode::StaleQuote));
        assert!(normal.codes().contains(&ViolationCode::ExceedsQty));

        let mut emergency = req;
        emergency.is_emergency = true;
        assert_eq!(
            evaluate(&emergency, &context, &registry()),
            Decision::Accept
        );
    }

    #[test]
    fn emergency_flag_still_rejects_malformed_shape() {
        let mut req = market_buy();
        req.is_emergency = true;
        req.side = "sideways".to_string(); // malformed regardless of emergency
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Malformed));
    }

    #[test]
    fn emergency_flag_still_rejects_bad_bracket_legs() {
        let mut req = market_buy();
        req.is_emergency = true;
        req.order_class = "bracket".to_string(); // missing take_profit/stop_loss
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
    }

    #[test]
    fn multiple_violations_are_all_reported() {
        let mut req = market_buy();
        req.instrument_id = "NOPE.US".to_string();
        req.side = "sideways".to_string();
        req.qty = None; // neither size
        let codes = evaluate(&req, &ctx(), &registry()).codes();
        assert!(codes.contains(&ViolationCode::UnknownInstrument));
        assert!(codes.contains(&ViolationCode::Malformed));
        assert!(codes.contains(&ViolationCode::BadSize));
    }

    // ---- proptest: totality + key invariants over arbitrary input ----
    use proptest::prelude::*;

    prop_compose! {
        fn arb_opt_string()(s in prop::option::of(".*")) -> Option<String> { s }
    }

    prop_compose! {
        fn arb_request()(
            instrument_id in ".*",
            side in ".*",
            order_type in ".*",
            order_class in ".*",
            qty in arb_opt_string(),
            notional in arb_opt_string(),
            limit_price in arb_opt_string(),
            stop_price in arb_opt_string(),
        ) -> OrderRequest {
            OrderRequest {
                instrument_id, side, order_type, order_class,
                qty, notional, limit_price, stop_price,
                ..Default::default()
            }
        }
    }

    proptest! {
        // Totality: evaluate must never panic, whatever the input — including
        // huge/garbage decimals that could overflow naive arithmetic.
        #[test]
        fn evaluate_never_panics(req in arb_request(), now in any::<i64>(), ts in any::<i64>()) {
            let mut context = ctx();
            context.now_ns = now;
            if let Some(q) = context.quote.as_mut() { q.ts_ns = ts; }
            let _ = evaluate(&req, &context, &registry());
        }

        // Marketability never fires on a non-limit order type.
        #[test]
        fn marketability_only_on_limit(order_type in "market|stop|stop_limit") {
            let mut req = market_buy();
            req.order_type = order_type;
            req.limit_price = Some("101".to_string());
            req.stop_price = Some("102".to_string());
            prop_assert!(!evaluate(&req, &ctx(), &registry())
                .codes()
                .contains(&ViolationCode::Marketable));
        }

        // A well-formed in-limits market buy accepts for any small positive qty.
        #[test]
        fn in_limits_market_buy_accepts(qty in 1u32..9_000) {
            let mut req = market_buy();
            req.qty = Some(qty.to_string());
            prop_assert_eq!(evaluate(&req, &ctx(), &registry()), Decision::Accept);
        }

        // Determinism: the same input yields the same decision.
        #[test]
        fn evaluate_is_deterministic(req in arb_request()) {
            let a = evaluate(&req, &ctx(), &registry());
            let b = evaluate(&req, &ctx(), &registry());
            prop_assert_eq!(a, b);
        }
    }
}
