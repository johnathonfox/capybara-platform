//! The validator suite. `evaluate` runs each validator, collecting every
//! violation (not fail-fast), and accepts iff none fire. Pure and **total** —
//! arbitrary/garbage input yields a `Reject`, never a panic (proptest enforces
//! this), so all money arithmetic is checked/saturating.

use std::str::FromStr;

use contracts::registry::{AssetClass, Provenance, Registry};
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
    well_formed(req, ctx, registry, &mut out);
    extended_hours(req, registry, &mut out);
    auction(req, ctx, registry, &mut out);
    bracket_legs(req, &mut out);
    advanced_order_class(req, registry, &mut out);
    shortability(req, ctx, &mut out);
    // Entry gates. An emergency close (panic/flatten) and an ordinary
    // reduce-only close both skip them: each is sized by
    // `close::closeable_side_qty` server-side and can only shrink a position,
    // and refusing an exit for a stale quote or a large size is the failure
    // these gates exist to prevent, not one they should cause.
    if !(req.is_emergency || req.is_reduce_only_close) {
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

/// Whether `tif` is an auction time in force: `opg` (the opening auction) or
/// `cls` (the closing auction). Alpaca holds these and fills them at the
/// auction price, not against the current touch.
fn is_auction(tif: &str) -> bool {
    matches!(tif, "opg" | "cls")
}

/// Opening/closing-auction eligibility, checked against Alpaca's rules
/// (docs.alpaca.markets "Orders at Alpaca", read 2026-10-05):
///
/// - `market` or `limit` only (market/limit-on-open, -on-close);
/// - whole shares only: fractional and notional orders are refused;
/// - no `bracket`/`oco`/`oto`; equities only (crypto has no auction);
/// - opg is rejected if submitted 09:28-19:00 ET, cls 15:50-19:00 ET;
///   after 19:00 either queues for the next session's auction.
///
/// Without this, `submit::order::build_alpaca_order` would rewrite a crypto
/// `opg` to `gtc` (crypto is always GTC) and send an ordinary resting order,
/// and the rest would come back as broker errors after minting a
/// `client_order_id`.
fn auction(req: &OrderRequest, ctx: &MarketContext, registry: &Registry, out: &mut Vec<Violation>) {
    let tif = req.time_in_force.as_str();
    if !is_auction(tif) {
        return;
    }
    let what = if tif == "opg" {
        "the opening auction (opg)"
    } else {
        "the closing auction (cls)"
    };
    if registry
        .instrument(&req.instrument_id)
        .is_some_and(|i| i.asset_class == AssetClass::Crypto)
    {
        out.push(violation(
            ViolationCode::AuctionUnsupported,
            format!("{what} is for US stocks only; crypto has no auction"),
        ));
        return;
    }
    if !matches!(req.order_type.as_str(), "market" | "limit") {
        out.push(violation(
            ViolationCode::AuctionUnsupported,
            format!(
                "{what} takes market or limit orders, got {:?}",
                req.order_type
            ),
        ));
    }
    if !req.order_class.is_empty() {
        out.push(violation(
            ViolationCode::AuctionUnsupported,
            format!(
                "{what} cannot be combined with order_class {:?}",
                req.order_class
            ),
        ));
    }
    if !matches!(money(&req.notional), Money::Absent) {
        out.push(violation(
            ViolationCode::AuctionUnsupported,
            format!("{what} needs a whole-share quantity, not a dollar amount"),
        ));
    }
    if let Money::Positive(q) = money(&req.qty) {
        if q.fract() != Decimal::ZERO {
            out.push(violation(
                ViolationCode::AuctionUnsupported,
                format!("{what} needs a whole-share quantity, got {q}"),
            ));
        }
    }
    if let Some(reason) = auction_window_closed(tif, ctx.now_ns) {
        out.push(violation(ViolationCode::AuctionUnsupported, reason));
    }
}

/// Alpaca's rejection window for an auction order submitted at `now_ns`, if
/// it is in one. Weekdays only: the broker queues a weekend submission for
/// Monday. Holidays and early closes are left to the broker.
fn auction_window_closed(tif: &str, now_ns: i64) -> Option<String> {
    use chrono::{Datelike, TimeZone, Timelike, Weekday};
    let secs = now_ns.div_euclid(1_000_000_000);
    let utc = chrono::DateTime::from_timestamp(secs, 0)?;
    let et = chrono_tz::America::New_York.from_utc_datetime(&utc.naive_utc());
    if matches!(et.weekday(), Weekday::Sat | Weekday::Sun) {
        return None;
    }
    let minutes = et.hour() * 60 + et.minute();
    let (open_cutoff, label) = match tif {
        "opg" => (
            9 * 60 + 28,
            "Opening-auction (opg) orders can't be placed between 9:28am and 7:00pm ET",
        ),
        "cls" => (
            15 * 60 + 50,
            "Closing-auction (cls) orders can't be placed between 3:50pm and 7:00pm ET",
        ),
        _ => return None,
    };
    (open_cutoff..19 * 60)
        .contains(&minutes)
        .then(|| format!("{label}; after 7:00pm they queue for the next session's auction"))
}

/// Extended-hours eligibility, checked against the broker's own rules.
///
/// Alpaca accepts `extended_hours` ONLY on a `limit` order with a limit price
/// and a `time_in_force` of `day` or `gtc`; anything else it rejects outright.
/// Enforcing it here rather than letting the broker do it means the operator
/// sees which rule they broke, in the same violation shape as everything else,
/// before an order is minted and a `client_order_id` reserved.
///
/// Crypto is refused because it has nothing to extend: it trades 24/7, and
/// silently accepting the flag there would suggest it did something.
///
/// Unset — the default and every bot order — reaches none of this.
fn extended_hours(req: &OrderRequest, registry: &Registry, out: &mut Vec<Violation>) {
    if !req.extended_hours {
        return;
    }
    if registry
        .instrument(&req.instrument_id)
        .is_some_and(|i| i.asset_class == AssetClass::Crypto)
    {
        out.push(violation(
            ViolationCode::ExtendedHoursUnsupported,
            "extended_hours is meaningless for crypto, which trades 24/7",
        ));
        return;
    }
    if req.order_type != "limit" {
        out.push(violation(
            ViolationCode::ExtendedHoursUnsupported,
            format!(
                "extended_hours requires a limit order, got {:?}",
                req.order_type
            ),
        ));
    }
    if !matches!(req.time_in_force.as_str(), "day" | "gtc") {
        out.push(violation(
            ViolationCode::ExtendedHoursUnsupported,
            format!(
                "extended_hours requires time_in_force day or gtc, got {:?}",
                req.time_in_force
            ),
        ));
    }
    // Alpaca refuses `bracket`, `oco` and `oto` with `extended_hours`
    // outright. Without this the request passes the gate, mints a
    // `client_order_id`, and is rejected at the broker -- burning an
    // idempotency key on an order that could never have existed, and
    // reporting a vendor error where a violation belongs. The two rules above
    // exist for exactly this reason; this one was simply missing.
    if !req.order_class.is_empty() {
        out.push(violation(
            ViolationCode::ExtendedHoursUnsupported,
            format!(
                "extended_hours cannot be combined with order_class {:?}; \
                 the broker refuses bracket, oco and oto out of hours",
                req.order_class
            ),
        ));
    }
}

/// Why an order that could open an unregistered equity is refused, or `None`
/// to let it through. Fails closed: without a definitive "tradable" from the
/// broker, nothing opens.
fn synthetic_open_refusal(req: &OrderRequest, ctx: &MarketContext) -> Option<String> {
    use crate::risk::asset::Listing;
    use crate::risk::request::SyntheticOpen;
    if let SyntheticOpen::Refused(why) = req.synthetic_open {
        return Some(why.reason().to_string());
    }
    match ctx.listing {
        Some(Listing::Tradable) => None,
        Some(Listing::NotTradable(why)) => Some(format!("the broker lists it as {why}")),
        Some(Listing::NotListed) => Some("the broker does not list it".to_string()),
        None => Some("its listing could not be verified with the broker".to_string()),
    }
}

/// Shape: known instrument, valid side/type, exactly-one positive size, and
/// price presence matching the order type.
fn well_formed(
    req: &OrderRequest,
    ctx: &MarketContext,
    registry: &Registry,
    out: &mut Vec<Violation>,
) {
    match registry.provenance(&req.instrument_id) {
        None => out.push(violation(
            ViolationCode::UnknownInstrument,
            format!("unknown instrument_id {:?}", req.instrument_id),
        )),
        // DECISIONS 20: an unregistered equity resolves so every exit path
        // can find it, but an order that could OPEN one passes the asset gate
        // (PLAN A3). Exits (reduce-only closes, flatten, panic) never do.
        Some(Provenance::Synthetic) if !(req.is_emergency || req.is_reduce_only_close) => {
            if let Some(reason) = synthetic_open_refusal(req, ctx) {
                out.push(violation(
                    ViolationCode::NotTradable,
                    format!("{}: {reason}", req.instrument_id),
                ));
            }
        }
        Some(_) => {}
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

    // Side-aware geometry (short-trading-design.md): a long (`buy`) bracket's
    // take-profit must sit ABOVE its stop-loss; a short (`sell`) bracket's
    // take-profit must sit BELOW its stop-loss (the bracket carries absolute
    // prices, so — unlike the spec's percentages — this is genuinely
    // direction-dependent). Inverted geometry is rejected. Only checked when
    // both legs parse as positive decimals (the presence/positivity checks
    // above already flagged anything else); a malformed side is already flagged
    // by `well_formed`, so it is not re-reported here.
    if let (Some(tp), Some(sl)) = (&req.take_profit, &req.stop_loss) {
        if let (Money::Positive(target), Money::Positive(stop)) =
            (money_str(&tp.limit_price), money_str(&sl.stop_price))
        {
            let inverted = match req.side.as_str() {
                "buy" => target <= stop,
                "sell" => target >= stop,
                _ => false,
            };
            if inverted {
                out.push(violation(
                    ViolationCode::BadBracketLeg,
                    format!(
                        "{} bracket geometry inverted: take_profit {target} vs stop_loss {stop}",
                        req.side
                    ),
                ));
            }
        }
    }
}

/// The classes Alpaca calls advanced. `simple` (or empty) is the default
/// class, and the one fractional and notional orders MUST use.
fn is_advanced_class(class: &str) -> bool {
    matches!(class, "bracket" | "oto" | "oco" | "otoco")
}

/// What an advanced order class needs from the order (BACKLOG F-18):
///
/// - not crypto at all: Alpaca refuses every advanced class on crypto, so the
///   operator is pointed at the post-fill stop instead of being told to
///   change the size, which would only reach the same broker refusal;
/// - a whole-share order: Alpaca refuses advanced classes on a fractional
///   `qty`, and a `notional` order is always fractional
///   (docs/verification/2026-08-04-r-bl8-bot-emitted-order.md).
///
/// Checked here so the caller gets a violation, not a vendor 502 that reads
/// as "nothing placed, retry" for an order that can never be accepted. The
/// auction gate refuses the same sizes for its own reason.
fn advanced_order_class(req: &OrderRequest, registry: &Registry, out: &mut Vec<Violation>) {
    let class = req.order_class.as_str();
    if !is_advanced_class(class) {
        return;
    }
    let crypto = registry
        .instrument(&req.instrument_id)
        .is_some_and(|i| i.asset_class == AssetClass::Crypto);
    if crypto {
        out.push(violation(
            ViolationCode::CryptoOrderClass,
            format!(
                "the broker refuses order_class {class} on crypto; a crypto buy is protected \
                 with protective_stop_px instead"
            ),
        ));
        return;
    }
    if matches!(money(&req.notional), Money::Positive(_)) {
        out.push(violation(
            ViolationCode::FractionalOrderClass,
            format!("order_class {class} needs a whole-share qty; a notional order is fractional"),
        ));
    } else if let Money::Positive(qty) = money(&req.qty) {
        if qty.fract() != Decimal::ZERO {
            out.push(violation(
                ViolationCode::FractionalOrderClass,
                format!("order_class {class} needs a whole-share qty, got {qty}"),
            ));
        }
    }
}

/// Shortability gate: a `sell` that would drive the net position below zero —
/// opening or increasing a SHORT (`net_position − order_qty < 0`) — is rejected
/// when the broker marks the asset non-shortable (`ctx.shortable ==
/// Some(false)`). A `buy` never opens a short; a `sell` that only closes or
/// reduces a long (net stays ≥ 0) is not gated. An unknown flag (`None`) does
/// not hard-block — the broker's own submit-time rejection is the backstop
/// (short-trading-design.md, decision 1). Notional sells carry no `qty` to
/// project the resulting net, so they are left to that broker backstop.
fn shortability(req: &OrderRequest, ctx: &MarketContext, out: &mut Vec<Violation>) {
    if req.side != "sell" {
        return;
    }
    let Money::Positive(qty) = money(&req.qty) else {
        return;
    };
    // A checked subtraction underflow means an astronomically large sell — that
    // can only be opening a short, so treat it as one.
    let opens_short = ctx
        .net_position
        .checked_sub(qty)
        .map(|net| net < Decimal::ZERO)
        .unwrap_or(true);
    if opens_short && ctx.shortable == Some(false) {
        out.push(violation(
            ViolationCode::NotShortable,
            format!(
                "sell of {qty} takes net {} short; asset is not shortable",
                ctx.net_position
            ),
        ));
    }
}

/// Immediate-marketability: a plain `limit` whose price is already through the
/// touch is effectively a market order. Applies ONLY to plain `limit` orders —
/// market/stop/stop_limit and bracket children bypass (a stop-limit's limit only
/// binds after the stop triggers, so comparing it to the current touch is
/// meaningless — LESSONS §2). Skipped when the market is closed or no quote.
fn marketability(req: &OrderRequest, ctx: &MarketContext, out: &mut Vec<Violation>) {
    // An auction limit (limit-on-open/close) fills at the auction price, not
    // against the current touch, so "marketable now" says nothing about it:
    // a limit-on-close buy above the ask is an ordinary order.
    if req.order_type != "limit"
        || req.is_bracket_child
        || !ctx.market_open
        || is_auction(&req.time_in_force)
    {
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

/// Reference price for notional estimation:
/// 1. for a `limit` or `stop_limit` order, the limit price, raised for a sell
///    to a two-sided quote's higher side;
/// 2. else, for a two-sided quote (both sides above zero), its higher side
///    `max(bid, ask)`, raised to the stop price for a `stop` order;
/// 3. else the stop price.
///
/// `None` when none is available, so `size_limits` fails closed.
///
/// The higher side, never the mid (BACKLOG `F-30`). A quote can carry a stub
/// side: IEX's own AAPL book after the close answered a `0.01` bid against a
/// `335.99` ask (`tests/fixtures/alpaca_latest_quote_aapl_iex.json`), whose mid
/// checks an order at half its price. The higher side bounds what a buy pays
/// (the ask) and what a sell gives up (the bid) alike, so a stub on one side
/// of a two-sided quote never lowers the estimate. A one-sided quote is not a
/// price: its only side may itself be the stub (a `0.01` bid with no ask).
/// The overnight-gap gate takes the same two-sided higher side
/// (`submit::gap_gate::quote_price`). A buy stop above the market fills near
/// its stop, so the stop raises it.
///
/// A limit bounds what a buy pays, but not what a sell trades: a sell limit
/// below the market fills at or above its limit, up to the market (BACKLOG
/// `F-32`). `marketability` refuses a plain one during the session, but not
/// while the market is closed, nor an auction (`opg`/`cls`) limit, and never a
/// stop-limit, so a sell of a million shares at a limit of `0.01` was sized at
/// 10,000. A sell's limit is raised to the two-sided quote's higher side,
/// which leaves a sell limit above the market at its limit. A stub ask can
/// therefore make a sell read as over the cap; that fails closed, as it does
/// for a market order. With no two-sided quote the limit stands alone, as
/// before: refusing there would refuse every resting sell limit whenever the
/// quote read fails.
///
/// Only a `limit` or `stop_limit` order's limit is a price. A stray
/// `limit_price` on a `market` or `stop` order is not refused upstream, and
/// it bounds nothing: such an order trades at the market or past its stop.
fn reference_price(req: &OrderRequest, ctx: &MarketContext) -> Option<Decimal> {
    let quoted = ctx
        .quote
        .as_ref()
        .filter(|q| q.bid > Decimal::ZERO && q.ask > Decimal::ZERO)
        .map(|q| q.bid.max(q.ask));
    let limited = matches!(req.order_type.as_str(), "limit" | "stop_limit");
    if let (true, Money::Positive(limit)) = (limited, money(&req.limit_price)) {
        return Some(match quoted {
            Some(px) if req.side == "sell" => limit.max(px),
            _ => limit,
        });
    }
    let stop = match money(&req.stop_price) {
        Money::Positive(stop) => Some(stop),
        _ => None,
    };
    match (quoted, stop) {
        (Some(px), Some(stop)) if req.order_type == "stop" => Some(px.max(stop)),
        (Some(px), _) => Some(px),
        (None, stop) => stop,
    }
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

    // The estimate, and for a qty-sized order the quantity and price it was
    // made from, so a refusal names the price it judged.
    let estimated = match &notional {
        Money::Positive(n) => Some((*n, None)),
        _ => match &qty {
            Money::Positive(q) => match reference_price(req, ctx) {
                Some(px) => match q.checked_mul(px) {
                    Some(product) => Some((product, Some((*q, px)))),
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
    if let Some((estimated, priced)) = estimated {
        size_enforced = true;
        if estimated > ctx.limits.max_notional {
            let basis = priced
                .map(|(q, px)| format!(" ({q} at {px})"))
                .unwrap_or_default();
            out.push(violation(
                ViolationCode::ExceedsNotional,
                format!(
                    "estimated notional {estimated}{basis} exceeds max {}",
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
            shortable: None,
            net_position: Decimal::ZERO,
            listing: None,
        }
    }

    fn market_sell() -> OrderRequest {
        let mut r = market_buy();
        r.side = "sell".to_string();
        r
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

    // ---- auction orders (opg / cls) ----

    /// `now_ns` for an Eastern wall-clock time on a weekday (Tue 2026-10-06,
    /// EDT, UTC-4) or a Saturday (2026-10-10).
    fn et_ns(day: u32, h: u32, m: u32) -> i64 {
        use chrono::TimeZone;
        chrono_tz::America::New_York
            .with_ymd_and_hms(2026, 10, day, h, m, 0)
            .unwrap()
            .timestamp()
            * 1_000_000_000
    }

    fn auction_ctx(day: u32, h: u32, m: u32) -> MarketContext {
        let mut c = ctx();
        c.now_ns = et_ns(day, h, m);
        // Keep the quote fresh relative to the new clock.
        if let Some(q) = c.quote.as_mut() {
            q.ts_ns = c.now_ns;
        }
        c
    }

    fn auction_codes(req: &OrderRequest, c: &MarketContext) -> Vec<String> {
        match evaluate(req, c, &registry()) {
            Decision::Accept => vec![],
            Decision::Reject(v) => v
                .into_iter()
                .filter(|v| v.code == ViolationCode::AuctionUnsupported)
                .map(|v| v.message)
                .collect(),
        }
    }

    #[test]
    fn a_whole_share_market_or_limit_auction_order_in_its_window_accepts() {
        // opg at 8:00pm the evening before, cls at 11:00am: both allowed.
        let mut opg = market_buy();
        opg.time_in_force = "opg".into();
        assert_eq!(
            evaluate(&opg, &auction_ctx(6, 20, 0), &registry()),
            Decision::Accept
        );
        let mut cls = market_buy();
        cls.time_in_force = "cls".into();
        cls.order_type = "limit".into();
        // A limit-on-close buy ABOVE the ask is ordinary: it fills at the
        // closing auction, so the marketable-limit gate must not fire.
        cls.limit_price = Some("105".into());
        assert_eq!(
            evaluate(&cls, &auction_ctx(6, 11, 0), &registry()),
            Decision::Accept
        );
    }

    #[test]
    fn auction_orders_inside_alpacas_rejection_window_are_refused() {
        let mut opg = market_buy();
        opg.time_in_force = "opg".into();
        for (h, m) in [(9, 28), (12, 0), (18, 59)] {
            assert_eq!(
                auction_codes(&opg, &auction_ctx(6, h, m)).len(),
                1,
                "opg at {h}:{m:02}"
            );
        }
        for (h, m) in [(9, 27), (19, 0), (3, 0)] {
            assert!(
                auction_codes(&opg, &auction_ctx(6, h, m)).is_empty(),
                "opg at {h}:{m:02}"
            );
        }
        let mut cls = market_buy();
        cls.time_in_force = "cls".into();
        assert!(auction_codes(&cls, &auction_ctx(6, 15, 49)).is_empty());
        let late = auction_codes(&cls, &auction_ctx(6, 15, 50));
        assert_eq!(late.len(), 1);
        assert!(late[0].contains("3:50pm and 7:00pm ET"), "{late:?}");
        // A Saturday submission queues for Monday at the broker.
        assert!(auction_codes(&cls, &auction_ctx(10, 16, 0)).is_empty());
    }

    #[test]
    fn auction_orders_must_be_whole_share_simple_market_or_limit_equity_orders() {
        let c = auction_ctx(6, 20, 0);
        let base = || {
            let mut r = market_buy();
            r.time_in_force = "opg".into();
            r
        };
        let mut stop = base();
        stop.order_type = "stop".into();
        stop.stop_price = Some("90".into());
        assert_eq!(auction_codes(&stop, &c).len(), 1);

        let mut frac = base();
        frac.qty = Some("1.5".into());
        assert_eq!(auction_codes(&frac, &c).len(), 1);

        let mut notional = base();
        notional.qty = None;
        notional.notional = Some("500".into());
        assert_eq!(auction_codes(&notional, &c).len(), 1);

        let mut bracket = base();
        bracket.order_class = "bracket".into();
        assert!(!auction_codes(&bracket, &c).is_empty());

        // Crypto would otherwise be rewritten to gtc by build_alpaca_order and
        // sent as an ordinary resting order.
        let mut crypto = base();
        crypto.instrument_id = "BTC-USD.X".into();
        crypto.qty = Some("1".into());
        let msgs = auction_codes(&crypto, &c);
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].contains("crypto"));
    }

    /// Extended hours is operator-requested and per-order (operator decision,
    /// 2026-08-16). The broker's rules are not advisory: Alpaca rejects an
    /// `extended_hours` order that is not a `limit`, and rejects any
    /// `time_in_force` outside {day, gtc}. Catching that here means the
    /// operator is told which rule they broke, in the same shape as every
    /// other rejection, instead of reading a broker error.
    fn extended_limit() -> OrderRequest {
        let mut r = market_buy();
        r.order_type = "limit".to_string();
        r.limit_price = Some("90".to_string());
        r.time_in_force = "day".to_string();
        r.extended_hours = true;
        r
    }

    #[test]
    fn an_extended_hours_limit_day_order_is_accepted() {
        assert_eq!(
            evaluate(&extended_limit(), &ctx(), &registry()),
            Decision::Accept
        );
    }

    #[test]
    fn extended_hours_also_accepts_gtc() {
        // Alpaca allows day OR gtc — not day alone.
        let mut req = extended_limit();
        req.time_in_force = "gtc".to_string();
        assert_eq!(evaluate(&req, &ctx(), &registry()), Decision::Accept);
    }

    #[test]
    fn extended_hours_on_a_market_order_is_rejected() {
        let mut req = extended_limit();
        req.order_type = "market".to_string();
        req.limit_price = None;
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExtendedHoursUnsupported));
    }

    #[test]
    fn extended_hours_with_an_ioc_time_in_force_is_rejected() {
        let mut req = extended_limit();
        req.time_in_force = "ioc".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExtendedHoursUnsupported));
    }

    /// A bracket is the shape a protected equity entry normally takes, so this
    /// is the combination an operator is most likely to try by hand — and
    /// Alpaca refuses all three advanced classes with `extended_hours`.
    /// Reaching the broker would burn a `client_order_id` on an order that
    /// could never have existed.
    #[test]
    fn extended_hours_with_an_order_class_is_rejected() {
        for class in ["bracket", "oco", "oto"] {
            let mut req = extended_limit();
            req.order_class = class.to_string();
            assert!(
                evaluate(&req, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::ExtendedHoursUnsupported),
                "{class} must be refused with extended_hours"
            );
        }
        // ...and the same request with no class is still accepted, so the loop
        // above is not passing on some unrelated violation.
        assert_eq!(
            evaluate(&extended_limit(), &ctx(), &registry()),
            Decision::Accept
        );
    }

    /// Crypto trades 24/7 and has no sessions to extend. Accepting the flag
    /// there would read as though it did something.
    #[test]
    fn extended_hours_on_crypto_is_rejected() {
        let mut req = extended_limit();
        req.instrument_id = "BTC-USD.X".to_string();
        req.time_in_force = "gtc".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExtendedHoursUnsupported));
    }

    /// The flag changes nothing when it is not set — every existing order
    /// keeps its current behaviour, including the ones the new rules would
    /// otherwise catch.
    #[test]
    fn without_the_flag_market_and_ioc_orders_are_unaffected() {
        let mut req = market_buy();
        req.time_in_force = "ioc".to_string();
        assert!(!evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::ExtendedHoursUnsupported));
    }

    #[test]
    fn unknown_instrument_is_rejected() {
        // Not a well-formed SYM.US id, and not in the registry. (`NOPE.US`
        // would now resolve as a synthetic equity: DECISIONS 20.)
        for id in ["NOPE", "nope.us", "BTCUSD.US", "DOGE-USD.X"] {
            let mut req = market_buy();
            req.instrument_id = id.to_string();
            assert!(
                evaluate(&req, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::UnknownInstrument),
                "{id}"
            );
        }
    }

    fn synthetic_open(
        allowed: bool,
        listing: Option<crate::risk::asset::Listing>,
    ) -> Vec<ViolationCode> {
        use crate::risk::request::SyntheticOpen;
        let mut req = market_buy();
        req.instrument_id = "F.US".to_string();
        req.synthetic_open = if allowed {
            SyntheticOpen::Allowed
        } else {
            SyntheticOpen::default()
        };
        let mut c = ctx();
        c.listing = listing;
        evaluate(&req, &c, &registry()).codes()
    }

    #[test]
    fn opening_an_unregistered_equity_needs_an_allowed_caller() {
        use crate::risk::asset::Listing;
        // Even a broker-tradable listing does not help a caller that is not
        // allowed (a bot, or the flag off).
        let codes = synthetic_open(false, Some(Listing::Tradable));
        assert!(codes.contains(&ViolationCode::NotTradable));
        assert!(!codes.contains(&ViolationCode::UnknownInstrument));
    }

    #[test]
    fn opening_an_unregistered_equity_needs_the_broker_to_say_tradable() {
        use crate::risk::asset::Listing;
        assert!(
            !synthetic_open(true, Some(Listing::Tradable)).contains(&ViolationCode::NotTradable)
        );
        for listing in [
            Some(Listing::NotTradable("inactive")),
            Some(Listing::NotListed),
            None, // lookup failed: fails closed
        ] {
            assert!(
                synthetic_open(true, listing).contains(&ViolationCode::NotTradable),
                "{listing:?}"
            );
        }
    }

    #[test]
    fn the_asset_gate_never_touches_a_registry_instrument() {
        let mut req = market_buy();
        req.synthetic_open = crate::risk::request::SyntheticOpen::default();
        let mut c = ctx();
        c.listing = Some(crate::risk::asset::Listing::NotListed);
        assert!(!evaluate(&req, &c, &registry())
            .codes()
            .contains(&ViolationCode::NotTradable));
    }

    #[test]
    fn exits_from_an_unregistered_equity_are_never_refused_for_it() {
        for (reduce_only, emergency) in [(true, false), (false, true)] {
            let mut req = market_buy();
            req.instrument_id = "F.US".to_string();
            req.side = "sell".to_string();
            req.is_reduce_only_close = reduce_only;
            req.is_emergency = emergency;
            let codes = evaluate(&req, &ctx(), &registry()).codes();
            assert!(!codes.contains(&ViolationCode::NotTradable), "{codes:?}");
            assert!(
                !codes.contains(&ViolationCode::UnknownInstrument),
                "{codes:?}"
            );
        }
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

    /// F-18: Alpaca takes an advanced order class on whole shares only.
    #[test]
    fn an_order_class_needs_a_whole_share_qty() {
        for class in ["bracket", "oto"] {
            let mut req = market_buy();
            req.order_class = class.to_string();
            req.take_profit = Some(TakeProfit {
                limit_price: "120".to_string(),
            });
            req.stop_loss = Some(StopLoss {
                stop_price: "90".to_string(),
                limit_price: None,
            });
            assert!(
                !evaluate(&req, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::FractionalOrderClass),
                "{class}: whole qty passes"
            );

            let mut frac = req.clone();
            frac.qty = Some("1.5".to_string());
            assert!(
                evaluate(&frac, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::FractionalOrderClass),
                "{class}: fractional qty refused"
            );

            let mut dollars = req.clone();
            dollars.qty = None;
            dollars.notional = Some("500".to_string());
            assert!(
                evaluate(&dollars, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::FractionalOrderClass),
                "{class}: notional refused"
            );
        }
        // oco/otoco are advanced too.
        for class in ["oco", "otoco"] {
            let mut req = market_buy();
            req.order_class = class.to_string();
            req.qty = Some("1.5".to_string());
            assert!(
                evaluate(&req, &ctx(), &registry())
                    .codes()
                    .contains(&ViolationCode::FractionalOrderClass),
                "{class}"
            );
        }
        // A simple order may be fractional or notional, whether the class is
        // left empty or sent explicitly as "simple" (review of F-18).
        for class in ["", "simple"] {
            let mut frac = market_buy();
            frac.order_class = class.to_string();
            frac.qty = Some("1.5".to_string());
            let mut dollars = market_buy();
            dollars.order_class = class.to_string();
            dollars.qty = None;
            dollars.notional = Some("500".to_string());
            for req in [frac, dollars] {
                assert!(
                    !evaluate(&req, &ctx(), &registry())
                        .codes()
                        .contains(&ViolationCode::FractionalOrderClass),
                    "{class:?}: {req:?}"
                );
            }
        }
    }

    /// F-18 review: an advanced class on crypto is refused for being crypto,
    /// not for its size, so the message cannot lead to a whole-unit retry the
    /// broker also refuses.
    #[test]
    fn an_order_class_on_crypto_is_refused_as_crypto() {
        let mut req = market_buy();
        req.instrument_id = "BTC-USD.X".to_string();
        req.order_class = "bracket".to_string();
        req.qty = Some("1".to_string());
        req.take_profit = Some(TakeProfit {
            limit_price: "120".to_string(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(),
            limit_price: None,
        });
        let codes = evaluate(&req, &ctx(), &registry()).codes();
        assert!(
            codes.contains(&ViolationCode::CryptoOrderClass),
            "{codes:?}"
        );
        assert!(
            !codes.contains(&ViolationCode::FractionalOrderClass),
            "{codes:?}"
        );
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

    // ---- the size cap's reference price (BACKLOG F-30) ----

    fn quoted(bid: &str, ask: &str) -> MarketContext {
        let mut c = ctx();
        c.quote = Some(Touch {
            bid: Decimal::from_str(bid).unwrap(),
            ask: Decimal::from_str(ask).unwrap(),
            ts_ns: 1_000,
        });
        c
    }

    fn priced_at(req: &OrderRequest, c: &MarketContext) -> Option<Decimal> {
        reference_price(req, c)
    }

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn a_market_order_is_priced_at_the_quotes_higher_side() {
        assert_eq!(priced_at(&market_buy(), &ctx()), Some(d("101")));
        assert_eq!(priced_at(&market_sell(), &ctx()), Some(d("101")));
        // A crossed book: the bid is the higher side.
        assert_eq!(
            priced_at(&market_buy(), &quoted("102", "101")),
            Some(d("102"))
        );
    }

    /// The captured IEX frame: a stub bid no longer halves the estimate, for a
    /// buy or a sell.
    #[test]
    fn a_stub_bid_never_lowers_the_estimate() {
        let c = quoted("0.01", "335.99");
        assert_eq!(priced_at(&market_buy(), &c), Some(d("335.99")));
        assert_eq!(priced_at(&market_sell(), &c), Some(d("335.99")));
    }

    /// A one-sided quote's only side may be the stub: a 0.01 bid with no ask
    /// would check a buy of a million shares at 10,000. It is not a price, so
    /// the order fails closed, or is bounded by the qty cap; a stop order
    /// falls back to its stop as with no quote. Both sides zero used to
    /// estimate 0 and pass as enforced.
    #[test]
    fn a_quote_that_is_not_two_sided_is_not_a_price() {
        for (bid, ask) in [("0.01", "0"), ("0", "50"), ("0", "0")] {
            let mut c = quoted(bid, ask);
            assert_eq!(priced_at(&market_buy(), &c), None, "{bid}/{ask}");
            assert_eq!(priced_at(&market_sell(), &c), None, "{bid}/{ask}");
            let mut stop = market_sell();
            stop.order_type = "stop".into();
            stop.stop_price = Some("45".into());
            assert_eq!(priced_at(&stop, &c), Some(d("45")), "{bid}/{ask}");
            c.limits.max_qty = None;
            let mut huge = market_buy();
            huge.qty = Some("1000000".into());
            assert!(
                evaluate(&huge, &c, &registry())
                    .codes()
                    .contains(&ViolationCode::UnpricedSize),
                "{bid}/{ask}"
            );
            c.limits.max_qty = Some(Decimal::from(10_000));
            assert_eq!(evaluate(&market_buy(), &c, &registry()), Decision::Accept);
        }
    }

    #[test]
    fn a_stop_is_raised_to_its_stop_price_and_a_limit_still_wins() {
        let mut buy_stop = market_buy();
        buy_stop.order_type = "stop".into();
        buy_stop.stop_price = Some("120".into());
        assert_eq!(priced_at(&buy_stop, &ctx()), Some(d("120")));
        let mut sell_stop = market_sell();
        sell_stop.order_type = "stop".into();
        sell_stop.stop_price = Some("90".into());
        assert_eq!(priced_at(&sell_stop, &ctx()), Some(d("101")));
        // No quote: the stop alone, as before.
        let mut bare = ctx();
        bare.quote = None;
        assert_eq!(priced_at(&sell_stop, &bare), Some(d("90")));
        let mut stop_limit = buy_stop.clone();
        stop_limit.order_type = "stop_limit".into();
        stop_limit.limit_price = Some("121".into());
        assert_eq!(priced_at(&stop_limit, &ctx()), Some(d("121")));
        let mut limit = market_buy();
        limit.order_type = "limit".into();
        limit.limit_price = Some("99".into());
        assert_eq!(priced_at(&limit, &quoted("0.01", "335.99")), Some(d("99")));
    }

    // ---- a sell's limit is raised to the market (BACKLOG F-32) ----

    fn sell_limit(px: &str) -> OrderRequest {
        let mut r = market_sell();
        r.order_type = "limit".into();
        r.limit_price = Some(px.into());
        r
    }

    #[test]
    fn a_sell_limit_below_the_market_is_priced_at_the_market() {
        assert_eq!(priced_at(&sell_limit("0.01"), &ctx()), Some(d("101")));
        assert_eq!(priced_at(&sell_limit("100.5"), &ctx()), Some(d("101")));
        // Above the market, the limit is the bound.
        assert_eq!(priced_at(&sell_limit("150"), &ctx()), Some(d("150")));
        let mut stop_limit = sell_limit("90");
        stop_limit.order_type = "stop_limit".into();
        stop_limit.stop_price = Some("95".into());
        assert_eq!(priced_at(&stop_limit, &ctx()), Some(d("101")));
    }

    /// A buy pays at most its limit: unchanged, below or above the market.
    #[test]
    fn a_buy_limit_is_still_priced_at_its_limit() {
        let mut buy = sell_limit("99");
        buy.side = "buy".into();
        assert_eq!(priced_at(&buy, &ctx()), Some(d("99")));
        buy.limit_price = Some("150".into());
        assert_eq!(priced_at(&buy, &ctx()), Some(d("150")));
    }

    /// With no two-sided quote there is no market to raise it to: the limit
    /// stands, rather than refusing every resting sell limit on a failed read.
    #[test]
    fn a_sell_limit_without_a_two_sided_quote_keeps_its_limit() {
        let mut bare = ctx();
        bare.quote = None;
        assert_eq!(priced_at(&sell_limit("0.01"), &bare), Some(d("0.01")));
        assert_eq!(
            priced_at(&sell_limit("0.01"), &quoted("0", "101")),
            Some(d("0.01"))
        );
    }

    /// A stray limit price on a market or stop order is not a price: the order
    /// trades at the market or past its stop, so a market buy carrying
    /// `limit_price: 0.01` is priced at the quote, not at 0.01.
    #[test]
    fn a_stray_limit_price_on_a_market_or_stop_order_is_ignored() {
        let mut market = market_buy();
        market.limit_price = Some("0.01".into());
        assert_eq!(priced_at(&market, &ctx()), Some(d("101")));
        let mut stop = market.clone();
        stop.order_type = "stop".into();
        stop.stop_price = Some("120".into());
        assert_eq!(priced_at(&stop, &ctx()), Some(d("120")));
        let mut bare = ctx();
        bare.quote = None;
        bare.limits.max_qty = None;
        assert_eq!(priced_at(&market, &bare), None);
        assert!(evaluate(&market, &bare, &registry())
            .codes()
            .contains(&ViolationCode::UnpricedSize));
    }

    /// The reach: after the close `marketability` is skipped, so only the size
    /// cap stands between a deep sell limit and the open.
    #[test]
    fn a_deep_sell_limit_after_the_close_is_refused_at_the_market() {
        let mut c = ctx();
        c.market_open = false;
        c.limits.max_notional = Decimal::from(25_000);
        c.limits.max_qty = None;
        let mut req = sell_limit("0.01");
        req.qty = Some("1000000".into());
        let Decision::Reject(violations) = evaluate(&req, &c, &registry()) else {
            panic!("a million at 101 is over 25,000");
        };
        let v = violations
            .iter()
            .find(|v| v.code == ViolationCode::ExceedsNotional)
            .expect("exceeds_notional");
        assert_eq!(
            v.message,
            "estimated notional 101000000 (1000000 at 101) exceeds max 25000"
        );
    }

    /// A refusal names the quantity and the price it judged.
    #[test]
    fn an_over_cap_estimate_names_its_price() {
        let mut c = quoted("0.01", "335.99");
        c.limits.max_notional = Decimal::from(25_000);
        let mut req = market_buy();
        req.qty = Some("100".into());
        let Decision::Reject(violations) = evaluate(&req, &c, &registry()) else {
            panic!("100 at 335.99 is over 25,000");
        };
        let v = violations
            .iter()
            .find(|v| v.code == ViolationCode::ExceedsNotional)
            .expect("exceeds_notional");
        assert_eq!(
            v.message,
            "estimated notional 33599.00 (100 at 335.99) exceeds max 25000"
        );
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

    // A reduce-only close gets the same three relaxations as an emergency
    // close: an oversized, stale-quoted, marketable limit exit is accepted.
    #[test]
    fn reduce_only_close_bypasses_marketability_freshness_and_size() {
        let mut context = ctx();
        context.now_ns = 100_000; // stale vs quote ts_ns=1000, max age 1000
        let mut req = oversized_emergency_close();
        req.is_reduce_only_close = true;
        assert_eq!(evaluate(&req, &context, &registry()), Decision::Accept);
    }

    // The case that bit in practice: a MARKET close with no quote cached and
    // no qty cap has no way to bound its size, so the entry gate rejects it
    // `UnpricedSize`. An exit must not be refused for that.
    #[test]
    fn reduce_only_market_close_with_no_quote_is_accepted() {
        let mut context = ctx();
        context.quote = None;
        context.limits.max_qty = None;
        let mut req = market_buy();
        req.side = "sell".to_string();

        assert!(evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::UnpricedSize));

        req.is_reduce_only_close = true;
        assert_eq!(evaluate(&req, &context, &registry()), Decision::Accept);
    }

    #[test]
    fn reduce_only_close_still_rejects_malformed_shape() {
        let mut req = market_buy();
        req.is_reduce_only_close = true;
        req.side = "sideways".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Malformed));
    }

    #[test]
    fn reduce_only_close_still_rejects_unknown_instrument() {
        let mut req = market_buy();
        req.is_reduce_only_close = true;
        req.instrument_id = "NOPE".to_string();
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::UnknownInstrument));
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
        req.instrument_id = "NOPE".to_string();
        req.side = "sideways".to_string();
        req.qty = None; // neither size
        let codes = evaluate(&req, &ctx(), &registry()).codes();
        assert!(codes.contains(&ViolationCode::UnknownInstrument));
        assert!(codes.contains(&ViolationCode::Malformed));
        assert!(codes.contains(&ViolationCode::BadSize));
    }

    // `client_order_id` is wire-settable metadata (like `strategy_id`): it
    // must never influence the risk decision.
    #[test]
    fn client_order_id_does_not_affect_the_risk_decision() {
        let mut without = market_buy();
        without.client_order_id = None;
        let mut with = market_buy();
        with.client_order_id = Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());

        assert_eq!(evaluate(&without, &ctx(), &registry()), Decision::Accept);
        assert_eq!(
            evaluate(&without, &ctx(), &registry()),
            evaluate(&with, &ctx(), &registry()),
        );
    }

    // ---- shortability gate (short-trading-design.md, slice 4) ----

    // A sell that opens a short (net 0 − 10 = −10 < 0) on a non-shortable asset
    // is rejected.
    #[test]
    fn short_opening_sell_on_non_shortable_asset_is_rejected() {
        let mut context = ctx();
        context.shortable = Some(false);
        context.net_position = Decimal::ZERO; // no long to reduce → sell opens a short
        let req = market_sell(); // qty 10
        assert!(evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
    }

    // The same short-opening sell passes when the broker marks the asset
    // shortable.
    #[test]
    fn short_opening_sell_on_a_shortable_asset_is_allowed() {
        let mut context = ctx();
        context.shortable = Some(true);
        context.net_position = Decimal::ZERO;
        let req = market_sell();
        assert!(!evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
        assert_eq!(evaluate(&req, &context, &registry()), Decision::Accept);
    }

    // A sell that only CLOSES/reduces an existing long (net 10 − 10 = 0, stays
    // ≥ 0) is never gated, even on a non-shortable asset.
    #[test]
    fn sell_that_only_closes_a_long_is_not_gated() {
        let mut context = ctx();
        context.shortable = Some(false);
        context.net_position = Decimal::from(10); // long 10; selling 10 → flat
        let req = market_sell();
        assert!(!evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
        assert_eq!(evaluate(&req, &context, &registry()), Decision::Accept);
    }

    // A sell that OVER-sells a small long into a net short (net 3 − 10 = −7) on
    // a non-shortable asset is rejected — it opens a short beyond the position.
    #[test]
    fn sell_beyond_the_long_into_a_net_short_is_gated() {
        let mut context = ctx();
        context.shortable = Some(false);
        context.net_position = Decimal::from(3);
        let req = market_sell(); // qty 10 > 3 long → net short
        assert!(evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
    }

    // A buy is never gated by shortability, even on a non-shortable asset.
    #[test]
    fn a_buy_is_never_gated_by_shortability() {
        let mut context = ctx();
        context.shortable = Some(false);
        context.net_position = Decimal::ZERO;
        let req = market_buy();
        assert!(!evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
    }

    // An unknown flag (None) does not hard-block a short-opening sell — the
    // broker's submit-time rejection is the backstop.
    #[test]
    fn unknown_shortability_flag_does_not_block() {
        let mut context = ctx();
        context.shortable = None;
        context.net_position = Decimal::ZERO;
        let req = market_sell();
        assert!(!evaluate(&req, &context, &registry())
            .codes()
            .contains(&ViolationCode::NotShortable));
    }

    // ---- side-aware bracket geometry (short-trading-design.md, slice 4) ----

    // A short (`sell`) bracket with stop BELOW / target ABOVE entry is the LONG
    // shape — inverted for a short — and must be rejected.
    #[test]
    fn short_bracket_with_long_geometry_is_rejected() {
        let mut req = market_sell();
        req.order_class = "bracket".to_string();
        req.take_profit = Some(TakeProfit {
            limit_price: "120".to_string(), // target above
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(), // stop below
            limit_price: None,
        });
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
    }

    // A short (`sell`) bracket with stop ABOVE / target BELOW entry is correct
    // short geometry and passes bracket validation.
    #[test]
    fn short_bracket_with_correct_short_geometry_passes() {
        let mut req = market_sell();
        req.order_class = "bracket".to_string();
        req.take_profit = Some(TakeProfit {
            limit_price: "90".to_string(), // target below
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "120".to_string(), // stop above
            limit_price: None,
        });
        assert!(!evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
    }

    // A long (`buy`) bracket with valid geometry (target above stop) is
    // unchanged — still accepted.
    #[test]
    fn long_bracket_with_valid_geometry_is_unchanged() {
        let mut req = market_buy();
        req.order_class = "bracket".to_string();
        req.take_profit = Some(TakeProfit {
            limit_price: "120".to_string(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "90".to_string(),
            limit_price: None,
        });
        assert!(!evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
        assert_eq!(evaluate(&req, &ctx(), &registry()), Decision::Accept);
    }

    // A long (`buy`) bracket with inverted geometry (target below stop) is now
    // rejected too — the symmetric direction-aware check.
    #[test]
    fn long_bracket_with_inverted_geometry_is_rejected() {
        let mut req = market_buy();
        req.order_class = "bracket".to_string();
        req.take_profit = Some(TakeProfit {
            limit_price: "90".to_string(), // target below stop → inverted long
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "120".to_string(),
            limit_price: None,
        });
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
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

        // F-30: with no limit, a two-sided quote prices a market order at no
        // less than either side (so never below the mid), and the notional
        // cap fires exactly when qty × max(bid, ask) is over it. A quote with
        // a side at zero is no price: with no qty cap the order fails closed.
        // Zero sides are drawn often (1 in 8) so both branches are exercised.
        #[test]
        fn the_size_cap_judges_the_quotes_higher_side(
            qty in 1u32..10_000,
            bid_cents in prop_oneof![1 => Just(0u32), 7 => 1u32..2_000_000],
            ask_cents in prop_oneof![1 => Just(0u32), 7 => 1u32..2_000_000],
            cap in 1u32..5_000_000,
            sell in any::<bool>(),
        ) {
            let (bid, ask) = (Decimal::new(bid_cents.into(), 2), Decimal::new(ask_cents.into(), 2));
            let mut c = ctx();
            c.quote = Some(Touch { bid, ask, ts_ns: 1_000 });
            c.limits.max_notional = Decimal::from(cap);
            c.limits.max_qty = None;
            let mut req = if sell { market_sell() } else { market_buy() };
            req.qty = Some(qty.to_string());
            let codes = evaluate(&req, &c, &registry()).codes();
            if bid_cents > 0 && ask_cents > 0 {
                let px = reference_price(&req, &c).unwrap();
                prop_assert!(px >= bid && px >= ask);
                prop_assert!(px >= (bid + ask) / Decimal::TWO);
                let over = Decimal::from(qty) * bid.max(ask) > Decimal::from(cap);
                prop_assert_eq!(codes.contains(&ViolationCode::ExceedsNotional), over);
                prop_assert!(!codes.contains(&ViolationCode::UnpricedSize));
            } else {
                prop_assert_eq!(reference_price(&req, &c), None);
                prop_assert!(codes.contains(&ViolationCode::UnpricedSize));
                prop_assert!(!codes.contains(&ViolationCode::ExceedsNotional));
            }
        }

        // F-32: a sell limit is never sized below its limit or either side of
        // a two-sided quote; a buy limit is sized at exactly its limit; with a
        // quote that is not two-sided, any limit stands alone. A stop-limit's
        // stop is drawn on its own, so a lower stop can never pull it down.
        #[test]
        fn a_limit_is_raised_to_the_market_for_a_sell_only(
            limit_cents in 1u32..2_000_000,
            stop_cents in 1u32..2_000_000,
            bid_cents in prop_oneof![1 => Just(0u32), 7 => 1u32..2_000_000],
            ask_cents in prop_oneof![1 => Just(0u32), 7 => 1u32..2_000_000],
            stop_limit in any::<bool>(),
        ) {
            let cents = |c: u32| Decimal::new(c.into(), 2);
            let (limit, bid, ask) = (cents(limit_cents), cents(bid_cents), cents(ask_cents));
            let mut c = ctx();
            c.quote = Some(Touch { bid, ask, ts_ns: 1_000 });
            let mut req = market_sell();
            req.order_type = if stop_limit { "stop_limit" } else { "limit" }.into();
            req.limit_price = Some(limit.to_string());
            req.stop_price = stop_limit.then(|| cents(stop_cents).to_string());
            let two_sided = bid_cents > 0 && ask_cents > 0;
            let sell = reference_price(&req, &c).unwrap();
            if two_sided {
                prop_assert_eq!(sell, limit.max(bid).max(ask));
            } else {
                prop_assert_eq!(sell, limit);
            }
            req.side = "buy".into();
            prop_assert_eq!(reference_price(&req, &c), Some(limit));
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
