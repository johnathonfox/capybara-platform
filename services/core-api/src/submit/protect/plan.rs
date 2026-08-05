//! Planning the post-fill protective stop (R-BL9) — the pure half: what order
//! protects a filled entry, and when it is safe to place one. No I/O; the
//! shell lives in [`super`] and [`super::db`].
//!
//! Alpaca will not attach a bracket to a crypto order at all
//! (`crypto orders not allowed for advanced order_class: otoco`) and refuses a
//! plain `stop` for crypto (`invalid order type for crypto order`). The only
//! broker-held crypto stop is a standalone `stop_limit` placed once the
//! position exists — so the entry records its intended level
//! (`order_submissions.protective_stop_px`) and this module turns that, plus
//! the actual filled quantity, into the order that protects it.
//!
//! **Why a `stop_limit` is a real compromise, stated plainly.** A stop-limit
//! priced too tightly does not fill in a fast move — the exact crash it exists
//! for. There is no way to get a plain market stop on crypto, so the limit is
//! placed a configurable distance THROUGH the stop
//! (`PROTECTIVE_STOP_SLIP_BPS`, default 50) to buy fill probability at the cost
//! of a worse price. Widening it trades slippage for certainty; narrowing it
//! does the reverse and can leave the position unprotected in precisely the
//! scenario that matters.

use contracts::proto::orders::Status;
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::oms::status::is_terminal;

/// Basis points the protective limit sits THROUGH the stop, so the order still
/// fills when price is moving fast. Env-overridable; see the module doc for the
/// trade-off this number encodes.
pub const DEFAULT_SLIP_BPS: i64 = 50;

pub fn slip_bps_from_env() -> Decimal {
    let raw = std::env::var("PROTECTIVE_STOP_SLIP_BPS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(DEFAULT_SLIP_BPS);
    // A negative offset would put the limit on the wrong side of the stop and
    // guarantee it never fills -- worse than no stop, because it would LOOK
    // protected. Clamp rather than trust the environment.
    Decimal::from(raw.max(0))
}

/// The protective order to place for a filled entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ProtectiveStop {
    pub side: String,
    pub qty: Decimal,
    pub stop_price: Decimal,
    pub limit_price: Decimal,
}

/// Plan the protective stop for an entry that filled.
///
/// `entry_side` is the side that OPENED the position (`"buy"` = long,
/// `"sell"` = short); the protective order is always the opposite. `None` when
/// there is nothing to protect — a zero/negative fill, or a non-positive stop
/// level, neither of which can produce a sane order.
pub fn plan(
    entry_side: &str,
    filled_qty: Decimal,
    stop_price: Decimal,
    slip_bps: Decimal,
) -> Option<ProtectiveStop> {
    if filled_qty <= Decimal::ZERO || stop_price <= Decimal::ZERO {
        return None;
    }
    let long = match entry_side {
        "buy" => true,
        "sell" => false,
        // An unrecognized side is not guessable, and guessing would place an
        // order on the wrong side of the book -- DOUBLING the position instead
        // of closing it. Refuse; the sweep reports it as unprotected.
        _ => return None,
    };

    let bps = Decimal::from(10_000);
    let ratio = slip_bps / bps;
    // The limit sits THROUGH the stop, in the direction the exit trades:
    // protecting a LONG means selling, so the limit goes BELOW the stop;
    // protecting a SHORT means buying, so it goes ABOVE. Reversing this is the
    // sign error that makes the order unfillable.
    let limit_price = if long {
        stop_price * (Decimal::ONE - ratio)
    } else {
        stop_price * (Decimal::ONE + ratio)
    };

    Some(ProtectiveStop {
        side: if long { "sell" } else { "buy" }.to_string(),
        qty: filled_qty,
        stop_price,
        limit_price,
    })
}

/// Render a planned stop as an Alpaca order body.
///
/// `venue_symbol` is the broker's own symbol (crypto order streams use
/// slashless ids — LESSONS), so the caller resolves it through the registry
/// rather than passing an instrument id. `time_in_force` is `gtc`: a crypto
/// close is rejected with `day` (LESSONS), and a protective stop that expired
/// at the end of the session would silently stop protecting.
pub fn to_alpaca_body(stop: &ProtectiveStop, venue_symbol: &str, client_order_id: &str) -> Value {
    json!({
        "symbol": venue_symbol,
        "qty": stop.qty.to_string(),
        "side": stop.side,
        "type": "stop_limit",
        "time_in_force": "gtc",
        "stop_price": stop.stop_price.to_string(),
        "limit_price": stop.limit_price.to_string(),
        "client_order_id": client_order_id,
    })
}

/// The idempotency key for a submission's protective order, for one attempt.
///
/// Derived from the entry's own `client_order_id`, so concurrent placers — the
/// fill trigger and the sweep racing each other — derive the same key and the
/// broker dedups them. Without that, a duplicated fill event would place two
/// stops, and the second would rest on after the first fills, selling a
/// position that no longer exists.
///
/// **Why `attempt` is part of it.** Alpaca enforces `client_order_id`
/// uniqueness against the account's entire order history, cancelled orders
/// included — so a key derived once is single-use. Observed live on 2026-08-04:
/// after the exit cancelled a stop and the row was re-armed, the sweep's
/// re-placement was refused as a duplicate and the recovery path resolved the
/// *cancelled* order, recording it as live protection. The ledger read
/// "protected" while nothing rested at the broker.
///
/// The attempt number resolves both halves: racers within one attempt still
/// collide onto one key, while a deliberate cancel bumps the counter and frees
/// a fresh one.
pub fn protective_client_order_id(entry_client_order_id: &str, attempt: i32) -> String {
    format!("{entry_client_order_id}-prot-{attempt}")
}

/// `order_submissions.side` (1 = buy, 2 = sell) as the string [`plan`] reads.
///
/// An unrecognized code maps to `""`, which `plan` refuses. The column is
/// written by `submit::db::side_code`, which itself maps an unknown side to 0 —
/// so this carries "we do not know which way this position faces" all the way
/// through to the refusal instead of inventing a direction along the way.
pub fn side_str(code: i16) -> &'static str {
    match code {
        1 => "buy",
        2 => "sell",
        _ => "",
    }
}

/// How many units the protective order may actually sell (or buy back).
///
/// `min(what we think filled, what the broker says is available)`, on the
/// broker's magnitude so a short position's negative quantity compares
/// correctly.
///
/// **Why this is not just `filled_qty`.** Alpaca fee-shaves a crypto buy: a
/// `0.0002` BTC fill leaves `0.0001995` available, and a stop for the full
/// `0.0002` is rejected outright — `403 40310000 insufficient balance for BTC
/// (requested: 0.0002, available: 0.0001995)`. Measured live on 2026-08-04,
/// where it left a real position unprotected. LESSONS has carried this rule for
/// the close path since the legacy system; the protective stop is a close in
/// waiting and obeys it identically.
///
/// Taking the MINIMUM, never the broker figure alone: if our ledger says less
/// filled than the broker has available — a partial view, another order's
/// position in the same instrument — protecting the larger amount would sell
/// units this entry never bought.
pub fn protective_qty(filled_qty: Decimal, broker_available: Decimal) -> Decimal {
    filled_qty.min(broker_available.abs())
}

/// Is this entry settled enough to protect?
///
/// Only a TERMINAL entry gets a stop. Terminal is absorbing in the OMS state
/// machine (`oms::status::advances`), so `filled_qty` can never change again —
/// which is precisely what makes a one-shot, idempotently-keyed order the right
/// size permanently.
///
/// Placing on a *partial* fill instead would pin the stop to a quantity the
/// entry then grows past, and because every attempt reuses the same
/// `client_order_id` ([`protective_client_order_id`]) the broker would dedup
/// the resize away — leaving the position under-protected while LOOKING
/// protected, which is worse than leaving it visibly unprotected.
///
/// The honest cost: between a partial fill and the terminal event the position
/// is live and unprotected. Bot entries are market orders, where that window is
/// milliseconds. The sweep deliberately does not close it either, because there
/// is nothing correct it could place — a stop sized to a moving quantity is the
/// same trap. Stated here rather than hidden.
pub fn should_protect(status: Status, filled_qty: Decimal) -> bool {
    is_terminal(status) && filled_qty > Decimal::ZERO
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// Protecting a LONG sells, with the limit BELOW the stop so the order can
    /// still fill while price is falling through it.
    #[test]
    fn a_long_is_protected_by_a_sell_with_the_limit_below_the_stop() {
        let p = plan("buy", d("0.5"), d("60000"), Decimal::from(50)).unwrap();
        assert_eq!(p.side, "sell");
        assert_eq!(p.qty, d("0.5"));
        assert_eq!(p.stop_price, d("60000"));
        assert_eq!(p.limit_price, d("59700.0"), "60000 * (1 - 0.005)");
        assert!(
            p.limit_price < p.stop_price,
            "a sell limit above the stop could not fill in a fall"
        );
    }

    /// Protecting a SHORT buys, with the limit ABOVE the stop. This is where
    /// the sign errors live -- B4-C1 is the standing reminder that the short
    /// path gets less exercise than the long one.
    #[test]
    fn a_short_is_protected_by_a_buy_with_the_limit_above_the_stop() {
        let p = plan("sell", d("2"), d("100"), Decimal::from(50)).unwrap();
        assert_eq!(p.side, "buy");
        assert_eq!(p.limit_price, d("100.500"), "100 * (1 + 0.005)");
        assert!(
            p.limit_price > p.stop_price,
            "a buy limit below the stop could not fill in a rise"
        );
    }

    /// Nothing to protect: no order, rather than a zero-quantity one the broker
    /// would reject anyway.
    #[test]
    fn nothing_is_planned_when_there_is_nothing_to_protect() {
        assert!(plan("buy", Decimal::ZERO, d("100"), Decimal::from(50)).is_none());
        assert!(plan("buy", d("-1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("buy", d("1"), Decimal::ZERO, Decimal::from(50)).is_none());
        assert!(plan("buy", d("1"), d("-5"), Decimal::from(50)).is_none());
    }

    /// An unrecognized side is refused rather than guessed. Guessing wrong
    /// would place an order that DOUBLES the position instead of closing it.
    #[test]
    fn an_unknown_entry_side_is_refused_not_guessed() {
        assert!(plan("", d("1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("BUY", d("1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("short", d("1"), d("100"), Decimal::from(50)).is_none());
    }

    /// A zero offset is legal and means "limit exactly at the stop" — the
    /// tightest, least fillable setting. It must not be silently rewritten.
    #[test]
    fn a_zero_offset_puts_the_limit_exactly_at_the_stop() {
        let p = plan("buy", d("1"), d("100"), Decimal::ZERO).unwrap();
        assert_eq!(p.limit_price, d("100"));
    }

    #[test]
    fn the_body_is_a_standalone_stop_limit_gtc_with_decimal_strings() {
        let p = plan("buy", d("0.5"), d("60000"), Decimal::from(50)).unwrap();
        let body = to_alpaca_body(&p, "BTCUSD", "capy-x-prot-0");

        assert_eq!(body["symbol"], "BTCUSD");
        assert_eq!(
            body["type"], "stop_limit",
            "a plain `stop` is refused for crypto"
        );
        assert_eq!(
            body["time_in_force"], "gtc",
            "a crypto close is rejected with `day`, and an expiring stop stops protecting"
        );
        assert_eq!(body["side"], "sell");
        assert_eq!(body["qty"], "0.5");
        assert_eq!(body["stop_price"], "60000");
        // Scale is preserved verbatim, trailing zeros and all -- the wire
        // carries the Decimal's own string form, never a reformatted float.
        assert_eq!(body["limit_price"], "59700.000");
        assert!(
            body.get("order_class").is_none(),
            "standalone, never an advanced order class -- that is what crypto refuses"
        );
    }

    /// The stop is sized to what the BROKER will let us sell. Alpaca fee-shaves
    /// a crypto buy, so a stop for the full filled quantity is rejected with
    /// `insufficient balance` and the position is left unprotected -- observed
    /// live on 2026-08-04, not hypothesised.
    #[test]
    fn the_protective_quantity_is_clamped_to_what_the_broker_holds() {
        // The live case: 0.0002 filled, 0.0001995 available after fees.
        assert_eq!(
            protective_qty(d("0.0002"), d("0.0001995")),
            d("0.0001995"),
            "a stop for the full fill is rejected outright"
        );
        // A short position reports a NEGATIVE available; magnitude is what counts.
        assert_eq!(protective_qty(d("5"), d("-5")), d("5"));
        assert_eq!(protective_qty(d("5"), d("-4.5")), d("4.5"));
        // Never the broker figure alone: protecting more than this entry bought
        // would sell units belonging to something else.
        assert_eq!(
            protective_qty(d("3"), d("10")),
            d("3"),
            "the ledger caps it from above"
        );
        // Nothing available: nothing to protect, and `plan` refuses a zero qty.
        assert_eq!(protective_qty(d("5"), Decimal::ZERO), Decimal::ZERO);
    }

    /// The side codes round-trip, and an unknown code stays unknown all the way
    /// into `plan`'s refusal rather than defaulting to a direction.
    #[test]
    fn side_codes_map_back_and_an_unknown_code_is_refused() {
        assert_eq!(side_str(1), "buy");
        assert_eq!(side_str(2), "sell");
        for unknown in [0i16, 3, -1] {
            assert_eq!(side_str(unknown), "");
            assert!(
                plan(side_str(unknown), d("1"), d("100"), Decimal::ZERO).is_none(),
                "code {unknown} must reach a refusal, not a guessed side"
            );
        }
    }

    /// Only a terminal entry is protected. A partial fill is a live, unprotected
    /// position -- but protecting it would size the one-shot stop to a quantity
    /// the entry is still growing past, and the shared key means it could never
    /// be resized. Under-protected-but-looking-protected is the worse failure.
    #[test]
    fn only_a_terminal_entry_with_a_real_fill_is_protected() {
        assert!(should_protect(Status::Filled, d("0.5")));
        // Partially filled then canceled/expired: terminal, real position, protect.
        assert!(should_protect(Status::Canceled, d("3")));
        assert!(should_protect(Status::Expired, d("3")));

        assert!(
            !should_protect(Status::PartiallyFilled, d("3")),
            "still growing -- a one-shot stop would be pinned to the wrong size"
        );
        assert!(!should_protect(Status::Accepted, d("0")));
        assert!(!should_protect(Status::New, d("0")));
        assert!(!should_protect(Status::Unspecified, d("1")));

        // Terminal but nothing filled: no position exists, so nothing to protect.
        assert!(!should_protect(Status::Canceled, Decimal::ZERO));
        assert!(!should_protect(Status::Rejected, Decimal::ZERO));
        assert!(!should_protect(Status::Filled, Decimal::ZERO));
    }

    /// The protective order's key is derived from the entry's, so every retry
    /// path -- the fill trigger firing twice, or the sweep racing it -- lands on
    /// the same key and the broker dedups it.
    #[test]
    fn the_protective_key_is_derived_from_the_entry_key_and_the_attempt() {
        assert_eq!(protective_client_order_id("capy-abc", 0), "capy-abc-prot-0");
        assert_eq!(
            protective_client_order_id("capy-abc", 0),
            protective_client_order_id("capy-abc", 0),
            "stable within an attempt -- this is what dedups two concurrent placers"
        );
        // ...and DIFFERENT across attempts. Alpaca reserves a client_order_id
        // even after its order is cancelled, so reusing attempt 0's key after a
        // cancel is refused as a duplicate -- and the recovery path then
        // resolved the CANCELLED order and recorded it as live protection
        // (observed live 2026-08-04). Without this, a re-armed position could
        // never actually be re-protected.
        assert_ne!(
            protective_client_order_id("capy-abc", 0),
            protective_client_order_id("capy-abc", 1),
            "a re-armed position must be able to get a NEW broker order"
        );
        assert_eq!(protective_client_order_id("capy-abc", 2), "capy-abc-prot-2");
    }
}
