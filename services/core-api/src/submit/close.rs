//! Pure protective-close sizing. A notional (fee-shaved) buy can leave broker
//! `qty_available` below our ledger qty, so a long sells `min(ledger,
//! available)` — never more than the broker says is sellable (LESSONS). A
//! short covers with a buy of the full short size — a cover is never
//! fee-shaved and is never shortability-gated (that gate only blocks sells),
//! so it is intentionally unclamped by `qty_available`. No I/O.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;

use crate::risk::request::OrderRequest;

/// The quantity to submit on a LONG protective close: `min(ledger,
/// available)`, clamped at zero (nothing closeable if either is
/// non-positive). Kept as a standalone helper for the long/sell fee-shave
/// case; `closeable_side_qty` is the side-aware entry point close/flatten
/// callers should use.
/// How far THROUGH the touch an extended-hours close is priced, in basis
/// points. Env: `CLOSE_EXTENDED_OFFSET_BPS`.
///
/// A limit priced AT the touch in a pre-market book is a limit that does not
/// fill; the offset is what makes this an exit rather than a hope.
///
/// **15 is measured, not chosen.** 36,426 SIP quotes across the registry's
/// equities over three sessions (2026-08-21, recorded in
/// `docs/superpowers/specs/2026-08-21-extended-hours-execution-spec.md`) say
/// what this number actually has to do: a sell priced *at* the bid already
/// crosses, so the offset only has to outrun the bid falling while the order is
/// in flight. On `SOXL`/`SOXS` out of hours that move is 6.4 bps at p95 and
/// 12.8 bps at p99 over ~2 seconds. 15 covers both.
///
/// It was 25, which is roughly double the requirement and — because the cost
/// against the mid is `half-spread + offset` — put live at 28.6 bps median
/// against the 25 the gate charged, i.e. live was the OPTIMISTIC side. At 15 it
/// is 18.6 median / 23.6 p95, under the gate, which is the safe direction.
const DEFAULT_EXTENDED_OFFSET_BPS: i64 = 15;

/// The promotion gate's own extended-session slippage default. **Must stay
/// equal to `backtest_gate`'s `extended_slippage_bps` default** — it is only a
/// fallback for reading the same env var, and if the two drift this module
/// would clamp against a figure the gate never charged.
///
/// Deliberately a separate constant from [`DEFAULT_EXTENDED_OFFSET_BPS`]. They
/// were one constant while they were the same number; sharing it meant lowering
/// the offset would silently lower the clamp ceiling too.
const DEFAULT_GATE_EXTENDED_SLIPPAGE_BPS: i64 = 25;

/// The offset must leave headroom under the gate, or live trading is the
/// optimistic side and the backtest flatters it — the direction that loses
/// money.
///
/// A COMPILE-time assertion, not a test: the two constants live apart precisely
/// so one can move without the other, and this is what stops them converging
/// silently. Raising the offset to meet the gate should fail the build and make
/// whoever does it read [`clamp_offset_to_gate`] first.
const OFFSET_LEAVES_HEADROOM_UNDER_GATE: () =
    assert!(DEFAULT_EXTENDED_OFFSET_BPS < DEFAULT_GATE_EXTENDED_SLIPPAGE_BPS);
const _: () = OFFSET_LEAVES_HEADROOM_UNDER_GATE;

/// The widest touch, as a share of its higher side, that an extended-hours limit
/// may be priced from (BACKLOG `F-31`). Out of hours a venue's own book can
/// carry a stub: IEX's AAPL book after the close answered a `0.01` bid against
/// a `335.99` ask (`tests/fixtures/alpaca_latest_quote_aapl_iex.json`), about
/// 10,000 bps wide, and a sell priced through that bid was sent at `0.01`.
/// Real out-of-hours books on what this platform trades are a few to tens of
/// bps wide, so 500 (5%) still prices any thin but genuine market and refuses
/// only a book that is not one.
const DEFAULT_EXTENDED_MAX_SPREAD_BPS: i64 = 500;

/// The configured spread bound, clamped to `[1, 2_000]` bps: a misconfiguration
/// can neither refuse every touch nor switch the bound off. The ceiling must
/// stay well under 10,000: a touch with both sides above zero is always
/// narrower than that (the IEX stub measures 9,999.7), so a bound of 10,000
/// would refuse nothing.
pub fn extended_close_max_spread_bps() -> Decimal {
    clamp_max_spread(common::config::env_parse(
        "CLOSE_EXTENDED_MAX_SPREAD_BPS",
        DEFAULT_EXTENDED_MAX_SPREAD_BPS,
    ))
}

/// The clamp itself, pure so it is tested rather than described.
pub fn clamp_max_spread(configured_bps: i64) -> Decimal {
    Decimal::from(configured_bps.clamp(1, 2_000))
}

/// How old the touch an extended-hours price is built from may be, in
/// seconds (BACKLOG `F-34`): `CLOSE_EXTENDED_MAX_QUOTE_AGE_SECS`.
///
/// Before `F-34` nothing bounded it. A close is reduce-only, so the risk
/// engine skips its freshness gate, and outside the regular session that
/// gate is skipped for every order anyway, so a limit could be priced 15 bps
/// through a level the market had left: a quote read that failed over to a
/// cache nothing was writing, or a latest quote from long before.
///
/// Generous on purpose. A SIP quote's stamp is when the best bid or offer
/// last CHANGED, so on a quiet after-hours book an unchanged quote minutes
/// old is still the book. Five minutes refuses a price nobody has confirmed
/// in a long while, and leaves a thin but live book closeable.
const DEFAULT_EXTENDED_MAX_QUOTE_AGE_SECS: i64 = 300;

/// The configured bound in nanoseconds, clamped to `[5, 3_600]` seconds: a
/// misconfiguration can neither refuse every touch nor switch the bound off.
pub fn extended_close_max_quote_age_ns() -> i64 {
    clamp_max_quote_age_secs(common::config::env_parse(
        "CLOSE_EXTENDED_MAX_QUOTE_AGE_SECS",
        DEFAULT_EXTENDED_MAX_QUOTE_AGE_SECS,
    ))
}

/// The clamp itself, pure so it is tested rather than described.
pub fn clamp_max_quote_age_secs(configured_secs: i64) -> i64 {
    configured_secs.clamp(5, 3_600) * 1_000_000_000
}

/// Whether a touch stamped `ts_ns` is young enough at `now_ns`. A stamp
/// ahead of our clock (skew) is not old.
pub fn touch_is_fresh(ts_ns: i64, now_ns: i64, max_age_ns: i64) -> bool {
    now_ns.saturating_sub(ts_ns) <= max_age_ns
}

/// A touch's width in bps of its higher side, `None` unless both sides are
/// above zero. Crossed books count by their absolute width, so a stub on
/// either side, crossed or not, reads as wide.
pub fn touch_spread_bps(bid: Decimal, ask: Decimal) -> Option<Decimal> {
    if bid <= Decimal::ZERO || ask <= Decimal::ZERO {
        return None;
    }
    let hi = bid.max(ask);
    ((hi - bid.min(ask)) * Decimal::from(10_000)).checked_div(hi)
}

/// The configured offset, clamped to the friction the promotion gate charges.
///
/// Clamping rather than erroring: a misconfiguration here must not stop an
/// operator closing a position after hours, and the clamp fails in the safe
/// direction (a tighter limit fills less often; a wider one would be a cost
/// the backtest never saw).
pub fn extended_close_offset_bps() -> Decimal {
    clamp_offset_to_gate(
        common::config::env_parse("CLOSE_EXTENDED_OFFSET_BPS", DEFAULT_EXTENDED_OFFSET_BPS),
        common::config::env_parse(
            "PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS",
            DEFAULT_GATE_EXTENDED_SLIPPAGE_BPS,
        ),
    )
}

/// The clamp itself, pure so the bound can be stated as a test rather than as a
/// comment: **the configured offset may never exceed the gate's slippage
/// figure.**
///
/// Read that literally — it is a bound on one PARAMETER by another, not a
/// guarantee about cost, and the doc here used to claim the stronger thing. The
/// gate charges its bps against a BAR price (`fills::slip` on `fill_bar.open`
/// or on the exit level); this offset is measured from the TOUCH. Two reference
/// points. The real cost against the mid is `half-spread + offset`, so a
/// configured value equal to the gate figure still lands ABOVE it — measured at
/// 28.6 bps median versus 25 charged, which is why the default is now 15 rather
/// than 25 (see [`DEFAULT_EXTENDED_OFFSET_BPS`]).
///
/// The clamp is still worth having: it stops a misconfiguration running away
/// from the gate entirely. It is simply not the proof of parity it read as.
pub fn clamp_offset_to_gate(configured_bps: i64, gate_bps: i64) -> Decimal {
    Decimal::from(configured_bps.clamp(0, gate_bps.max(0)))
}

/// The limit price for an extended-hours close: through the touch by
/// `offset_bps`, so it crosses rather than joins.
///
/// A sell prices BELOW the bid and a buy ABOVE the ask — the aggressive side
/// in both cases. Returns `None` without a usable touch, and the caller must
/// then not attempt an extended close at all: an extended-hours order has no
/// market fallback (the broker refuses `market` outside regular hours), so a
/// guessed price would be the only alternative and there is no honest way to
/// guess one.
///
/// A touch wider than `max_spread_bps` (see [`touch_spread_bps`]) is not a
/// usable touch either (BACKLOG `F-31`): one side of it is a stub, and pricing
/// through a `0.01` bid sends a sell at `0.01`. With `None` an operator's
/// close is refused with nothing sent (`close_unpriced` in `http.rs`; it used
/// to queue a market order for the next open, as a service principal's still
/// does), and an entry is not converted, so it stays a market order. A
/// bot-runtime entry (it carries `protective_stop_px`) is then refused out of
/// hours by #90; a plain service market order queues for the next open, as it
/// does with no quote at all.
pub fn extended_close_limit_px(
    side: &str,
    bid: Decimal,
    ask: Decimal,
    offset_bps: Decimal,
    max_spread_bps: Decimal,
) -> Option<Decimal> {
    if touch_spread_bps(bid, ask)? > max_spread_bps {
        return None;
    }
    let factor = offset_bps / Decimal::from(10_000);
    let px = match side {
        "sell" => bid * (Decimal::ONE - factor),
        "buy" => ask * (Decimal::ONE + factor),
        _ => return None,
    };
    // Rounded before the check: a sub-penny touch must not price `0.00`.
    let px = px.round_dp(2);
    (px > Decimal::ZERO).then_some(px)
}

pub fn closeable_qty(ledger_qty: Decimal, qty_available: Decimal) -> Decimal {
    let m = ledger_qty.min(qty_available);
    if m > Decimal::ZERO {
        m
    } else {
        Decimal::ZERO
    }
}

/// The side that closes a ledger position: a long SELLS, a short BUYS, a flat
/// ledger has none. The side [`closeable_side_qty`] picks, decided from the
/// ledger alone, so a close can be priced before the broker is read.
pub fn close_side(ledger_qty: Decimal) -> Option<&'static str> {
    if ledger_qty > Decimal::ZERO {
        Some("sell")
    } else if ledger_qty < Decimal::ZERO {
        Some("buy")
    } else {
        None
    }
}

/// Side-aware close sizing from a signed net-position ledger:
/// - LONG (`ledger_qty > 0`): `("sell", min(ledger, qty_available))` — the
///   existing fee-shave clamp; the result always keeps net position ≥ 0, so
///   it can never trip the shortability gate (Task 4), which only blocks a
///   sell that would take net position below zero.
/// - SHORT (`ledger_qty < 0`): `("buy", min(abs(ledger), abs(qty_available)))`
///   — cover the short, but never more than the broker actually still holds.
/// - FLAT (`ledger_qty == 0`): `None`, nothing closeable.
///
/// # Why the SHORT branch is clamped (B4-C1)
///
/// It used to be unclamped, on the reasoning that `qty_available` is a
/// sell/fee-shave concept and a buy is never shortability-gated. That is true,
/// and beside the point: **the ledger does not move until a cover FILLS.**
///
/// Reproduced live on 2026-08-05 with a filled 1-share AAPL short. Close #1
/// filled — broker flat — while the ledger still read `-1`; a close #2 issued
/// inside that window sized from the stale ledger, bought the whole short
/// again, and left the account **LONG 1 with no protective legs**. Neither
/// guard caught it: the risk engine's only net rule blocks a *sell* below zero,
/// not a *buy* above it (`risk/validate.rs`), and Alpaca had no position left
/// to reserve, so the second cover was simply a new long. See
/// `docs/verification/2026-08-05-b4c1-double-close-short.md`.
///
/// `qty_available` mirrors the position's sign (`-1` for a short of 1,
/// measured), so the clamp compares magnitudes. A 404 — no position at all —
/// reads as zero, which is exactly the state that must produce NO order.
pub fn closeable_side_qty(
    ledger_qty: Decimal,
    qty_available: Decimal,
) -> Option<(&'static str, Decimal)> {
    if ledger_qty > Decimal::ZERO {
        let qty = closeable_qty(ledger_qty, qty_available);
        if qty > Decimal::ZERO {
            Some(("sell", qty))
        } else {
            None
        }
    } else if ledger_qty < Decimal::ZERO {
        // Magnitudes: `qty_available` carries the position's sign.
        let qty = ledger_qty.abs().min(qty_available.abs());
        if qty > Decimal::ZERO {
            Some(("buy", qty))
        } else {
            // The broker holds nothing left to cover -- an earlier cover already
            // filled (or is resting and holding the quantity). Buying here would
            // OPEN a long, not close a short. B4-C1.
            None
        }
    } else {
        None
    }
}

/// Whether the ledger says we hold a position that the broker reports no
/// available quantity for — the fingerprint of a resting order reserving the
/// whole balance.
///
/// This is the state a crypto protective stop produces. Alpaca gives crypto no
/// OCO, so protection rests as a standalone `stop_limit` sized to the entire
/// position, and while it rests `qty_available` is 0. [`closeable_side_qty`]
/// then sells `min(ledger, 0)` = nothing, and the close reports "nothing
/// closeable" about a position that is plainly there. Measured live 2026-08-04
/// (R-BL10) and hit again from the MANUAL path on 2026-08-17.
///
/// `bot-runtime` handles this by cancelling before it exits, but it knows the
/// protection shape from its spec and this handler does not. So the trigger
/// here is the observable symptom rather than the cause.
///
/// **An attached equity bracket reserves the position too** — measured on the
/// account 2026-08-20, and an earlier version of this doc claimed the opposite.
/// So for an equity this is true essentially whenever protection rests, and the
/// close cancels the bracket before reducing. `protect::sweep_unprotected`
/// re-arms whatever is left afterwards.
///
/// Deliberately requires a non-zero ledger. Flat-and-unavailable is genuinely
/// nothing to close, and cancelling resting orders in that state would be an
/// unrelated side effect on somebody else's order.
///
/// And requires the broker to HOLD a position: `broker_avail` is `None` when
/// the position lookup 404s (#91). A 404 and a fully reserved balance both
/// used to arrive here as `0`, so a ledger that disagreed with a flat broker —
/// crypto fee dust before its CFEE posts, an unconsumed fill — read as
/// "reserved" and cancelled every open order on the symbol, then answered
/// "nothing closeable" anyway. Nothing held means nothing is reserved.
pub fn balance_is_reserved(ledger_qty: Decimal, broker_avail: Option<Decimal>) -> bool {
    !ledger_qty.is_zero() && broker_avail.is_some_and(|avail| avail.is_zero())
}

/// Relative dust tolerance for a CRYPTO close's gap between target and
/// submitted quantity, forgiven as fee-shave dust rather than reported as a
/// naked shortfall. See [`partial_close_shortfall`].
///
/// Derived from Alpaca's own documented ceiling, not a round number: the
/// LONG clamp's only legitimate source of gap is a notional crypto buy's fee
/// shave (LESSONS), and Alpaca's maximum crypto taker fee is ~0.25%. This
/// constant is set to roughly **2x** that bound (0.50%) — enough headroom to
/// comfortably cover the fee shave (the ~0.3% typical case
/// `fee_shave_available_below_ledger_sells_available` pins below) without
/// approaching a magnitude a genuine partial release would plausibly leave
/// unclosed. Do not round this back up to "close enough to 1%": the old 1%
/// figure was roughly 4x the real crypto bound and was picked without this
/// derivation.
fn crypto_dust_tolerance() -> Decimal {
    Decimal::new(5, 3) // 0.005 == 0.50%
}

/// Whether the gap between `target_qty` (the full quantity a caller intended
/// to close) and `submitted_qty` (what the close order actually asked the
/// broker to trade) is material enough to report the position as still
/// unprotected, rather than legitimate fee-shave dust.
///
/// [`closeable_side_qty`]'s LONG clamp (`min(ledger, available)`) can itself
/// produce a small gap when a notional buy's fee shave leaves broker
/// `qty_available` a hair under the ledger qty (LESSONS). That gap is the
/// clamp working as designed, not a broker failing to release held shares —
/// Alpaca's cancel is accepted at `204` but settles `pending_cancel`
/// asynchronously, so the release is NOT guaranteed synchronous with the
/// cancel response, and it must not be reported as unprotected.
///
/// **The tolerance is asset-class-aware, because the legitimate source of the
/// gap is asset-class-aware:**
/// - `Crypto`: [`crypto_dust_tolerance`] (~0.50%, derived from Alpaca's ~0.25%
///   max crypto taker fee) — the only legitimate source of this gap.
/// - Everything else (US equities): **zero** tolerance. Equity trading here is
///   not fee-free — Alpaca's smart order router charges a per-share fee — but
///   that fee settles in **cash**, it is not deducted from the shares
///   received: a 100-share buy leaves 100 shares held. So no equity fee moves
///   `qty_available` below the ledger, and the legitimate gap is exactly zero.
///   Any equity gap is an unreleased `pending_cancel` hold, which is precisely
///   the hazard this check exists to report, not dust to forgive. This is why
///   `CLAUDE.md` scopes the fee-shave lesson to crypto: the distinguishing
///   property is not *whether* there are fees, but whether the fee comes out
///   of the asset quantity.
///
///   **If a live panic ever reports routine sub-1% equity shortfalls, this
///   assumption is wrong** — re-derive the tolerance from the observed shave
///   rather than widening it to a round number. Erring toward zero is
///   deliberate: too tight yields a false "unprotected" report (safe, merely
///   noisy), while too loose silently forgives a real shortfall (a position
///   left with no stop and no mention). Only the second error costs money.
///
/// This is deliberately a pure *relative* tolerance with no absolute cap: the
/// legitimate gap it forgives (a percentage-based exchange fee) is itself
/// relative, so a relative bound is the dimensionally correct one and scales
/// correctly with position size. An absolute cap layered on top would either
/// be too tight for a legitimately large crypto position's proportional fee
/// shave, or too loose to matter for a small one — it has no principled
/// derivation the way the percentage bound does, so none is added.
///
/// Returns the gap when it is material (`Some`), `None` when there is no gap
/// or the gap is within tolerance. Both inputs are assumed non-negative
/// (callers pass `net_qty.abs()` and a parsed submitted quantity). A short
/// cover is unclamped by [`closeable_side_qty`] (it buys the whole
/// `abs(net_qty)`), so `submitted_qty == target_qty` there and this always
/// returns `None` — no side-awareness needed, the same rule covers both
/// sides. The comparison is inclusive (`>=`), so a gap sitting exactly on the
/// tolerance boundary is treated as material and reported, not forgiven —
/// the old 1% tolerance's strict `>` let an exactly-at-the-limit gap through
/// silently, which is exactly the kind of edge this branch exists to close.
///
/// Pure: no I/O, no clock.
pub fn partial_close_shortfall(
    target_qty: Decimal,
    submitted_qty: Decimal,
    asset_class: AssetClass,
) -> Option<Decimal> {
    if target_qty <= Decimal::ZERO {
        return None;
    }
    let gap = target_qty - submitted_qty;
    if gap <= Decimal::ZERO {
        return None;
    }
    let tolerance = match asset_class {
        AssetClass::Crypto => crypto_dust_tolerance(),
        AssetClass::UsEquity => Decimal::ZERO,
    };
    if gap / target_qty >= tolerance {
        Some(gap)
    } else {
        None
    }
}

/// Fixed per-instrument absolute floor (base-asset units), below which a
/// broker-truth CRYPTO residual is eligible for fee-shave forgiveness by
/// [`naked_residual_shortfall`], regardless of what fraction of a reference
/// quantity it represents.
///
/// This exists because [`naked_residual_shortfall`]'s usual relative
/// tolerance denominator is the panic sweep's ledger-derived target — the
/// same untrusted number [`naked_residual_shortfall`]'s whole caller chain
/// (`admin::panic::naked_broker_positions`, I9) exists to distrust. A
/// relative-only bound lets an over-counted target manufacture arbitrary
/// headroom: a ledger target of 10 against a real 0.04 residual is 0.4%,
/// comfortably under [`crypto_dust_tolerance`]'s 0.50% bound, yet 0.04 is
/// more than 10x the largest genuine fee-shave dust exercised anywhere in
/// this codebase (`fee_shave_available_below_ledger_sells_available`: 0.003
/// on a comparably-sized ~1-unit position). No purely relative rule built
/// from (target, residual) alone can separate those two cases — they have
/// nearly identical ratios to an untrusted target by construction — so an
/// absolute, target-independent ceiling is required.
///
/// `0.01` is roughly 3x that largest known genuine-dust magnitude (0.003):
/// the same "headroom over the known bound" derivation spirit as
/// [`crypto_dust_tolerance`]'s own 2x-the-max-fee sizing, picked to sit
/// comfortably above real fee-shave residue while still catching a residual
/// on the order of a meaningful fraction of a whole unit.
///
/// **This is deliberately NOT price-aware** — it is a fixed quantity, not a
/// notional value, so it is not perfectly asset-scale-invariant across
/// instruments with very different per-unit prices. Both crypto instruments
/// currently in `contracts/registry/instruments.yaml` (`BTC-USD.X`,
/// `ETH-USD.X`) trade at prices where 0.01 units is non-trivial notional
/// either way. If a low-price/high-supply crypto instrument is ever
/// registered, re-derive this — ideally as a notional (price-aware) bound —
/// rather than assuming a fixed quantity still separates dust from a real
/// residual; that needs a market-data input this function deliberately does
/// not take (it stays pure: no I/O, no clock, same as everything else here).
fn crypto_residual_absolute_floor() -> Decimal {
    Decimal::new(1, 2) // 0.01
}

/// Whether a broker-truth RESIDUAL quantity left open after a panic sweep's
/// close attempt is material enough to report the position as unprotected —
/// answers a different question than [`partial_close_shortfall`] and, as of
/// I9 Minor Finding 1, uses a different rule. Do not merge these two
/// functions or route this caller back through `partial_close_shortfall`.
///
/// [`partial_close_shortfall`] answers *"did the close submit what it
/// **intended** to submit?"* — correctly denominated by the caller's own
/// `target_qty`, because that caller (`admin::panic::close_shortfall_message`,
/// the per-instrument close-shortfall check) is asking whether the close did
/// what it was told to do. The ledger's target is the right frame of
/// reference for that question; nothing here changes that caller.
///
/// This function instead answers *"is the amount broker truth says is
/// **still open** (`residual_qty`) explainable as fee-shave dust, or is it a
/// real naked position?"* — and here the ledger's target is exactly the
/// number this question exists to distrust (see `naked_broker_positions`'s
/// doc for why: an entry the ledger under- or over-counts is precisely what
/// this check exists to catch). Two independent gates must BOTH pass for
/// `residual_qty` to be forgiven as dust:
///
/// - **Relative**: `residual_qty / target_qty` under the same asset-class
///   tolerance [`partial_close_shortfall`] uses (crypto ~0.50%, equity
///   zero) — still useful when the ledger's target happens to be roughly
///   right, and cheap to keep.
/// - **Absolute**: `residual_qty` under [`crypto_residual_absolute_floor`]
///   (crypto only — equity's zero relative tolerance already flags any
///   nonzero residual on its own, so no absolute gate is needed there). This
///   is the I9 Minor 1 fix: it catches exactly what the relative gate alone
///   cannot — a real, meaningfully-sized residual that only *looks* small
///   because the ledger's target was inflated. It also fixes I9 Minor 2 as a
///   consequence: `admin::panic::broker_positions_resolved`'s
///   `Decimal::from_str(&p.qty).unwrap_or(Decimal::ONE)` fallback is meant to
///   "fail toward reporting" an unparseable vendor quantity, but against a
///   large enough enumerated target that `1` landed inside the old
///   relative-only tolerance and was silently forgiven — defeating the
///   fallback's stated intent. The absolute floor closes that gap too: `1`
///   is always well above `0.01`.
///
/// Returns the residual as `Some` (material — report it) when either gate
/// fails, `None` when both pass. `target_qty <= 0` is treated as
/// automatically material — there is no legitimate target for `residual_qty`
/// to be dust "against" at all — mirroring how `naked_broker_positions`'
/// caller only reaches this function once an enumerated target exists; this
/// function stays safe on its own even if that upstream invariant is ever
/// weakened. `residual_qty <= 0` is never material — nothing to protect.
///
/// Pure: no I/O, no clock.
pub fn naked_residual_shortfall(
    residual_qty: Decimal,
    target_qty: Decimal,
    asset_class: AssetClass,
) -> Option<Decimal> {
    if residual_qty <= Decimal::ZERO {
        return None;
    }
    if target_qty <= Decimal::ZERO {
        return Some(residual_qty);
    }
    let relative_tolerance = match asset_class {
        AssetClass::Crypto => crypto_dust_tolerance(),
        AssetClass::UsEquity => Decimal::ZERO,
    };
    let within_relative_tolerance = residual_qty / target_qty < relative_tolerance;
    let within_absolute_floor = match asset_class {
        AssetClass::Crypto => residual_qty < crypto_residual_absolute_floor(),
        AssetClass::UsEquity => false,
    };
    if within_relative_tolerance && within_absolute_floor {
        None
    } else {
        Some(residual_qty)
    }
}

/// The order `POST /positions/{id}/close` sends: a market order, or — in the
/// extended session — a limit priced through the touch. `qty` must come from
/// [`closeable_side_qty`], which is what makes the request reduce-only and
/// therefore safe to mark `is_reduce_only_close` (it skips the entry gates;
/// see that field). Nothing else may construct a request with that flag set.
pub fn close_order_request(
    instrument_id: &str,
    side: &str,
    qty: Decimal,
    tif: &str,
    extended_limit_px: Option<Decimal>,
) -> OrderRequest {
    match extended_limit_px {
        Some(limit_px) => OrderRequest {
            instrument_id: instrument_id.to_string(),
            side: side.to_string(),
            order_type: "limit".to_string(),
            limit_price: Some(limit_px.to_string()),
            qty: Some(qty.to_string()),
            time_in_force: tif.to_string(),
            extended_hours: true,
            is_reduce_only_close: true,
            ..Default::default()
        },
        None => OrderRequest {
            instrument_id: instrument_id.to_string(),
            side: side.to_string(),
            order_type: "market".to_string(),
            qty: Some(qty.to_string()),
            time_in_force: tif.to_string(),
            is_reduce_only_close: true,
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// `F-34`: a touch older than the bound prices no extended close; a stamp
    /// ahead of our clock is not old; and no setting switches the bound off
    /// or makes it refuse everything.
    #[test]
    fn an_extended_touch_has_a_bounded_age() {
        let max = clamp_max_quote_age_secs(300);
        assert_eq!(max, 300_000_000_000);
        let now = 1_000_000_000_000;
        assert!(touch_is_fresh(now - max, now, max));
        assert!(!touch_is_fresh(now - max - 1, now, max));
        assert!(touch_is_fresh(now + 5_000_000_000, now, max), "clock skew");
        assert_eq!(clamp_max_quote_age_secs(0), 5_000_000_000);
        assert_eq!(clamp_max_quote_age_secs(-1), 5_000_000_000);
        assert_eq!(clamp_max_quote_age_secs(i64::MAX), 3_600_000_000_000);
        assert!(!touch_is_fresh(i64::MIN, now, max), "no overflow");
    }

    /// The exact live failure of 2026-08-17: a filled crypto entry with its
    /// protective stop_limit resting. The broker reserves the whole balance, so
    /// `qty_available` is 0 while the ledger plainly holds the position — and
    /// the close reported "nothing closeable" about it.
    #[test]
    fn a_reserved_crypto_position_is_recognised() {
        assert!(balance_is_reserved(d("0.00049875"), Some(d("0"))));
        // Shorts reserve the same way; the ledger side must not matter.
        assert!(balance_is_reserved(d("-0.00049875"), Some(d("0"))));
    }

    /// A position the broker reports as fully (or partly) available is not
    /// reserved, so nothing is cancelled.
    ///
    /// This is a statement about `(ledger, avail)` and nothing else. It is NOT
    /// evidence that any particular protection shape leaves `avail` non-zero —
    /// an equity bracket does reserve, measured 2026-08-20, which is why the
    /// doc above no longer claims otherwise.
    #[test]
    fn an_unreserved_position_is_left_alone() {
        assert!(!balance_is_reserved(d("10"), Some(d("10"))));
        assert!(
            !balance_is_reserved(d("10"), Some(d("4"))),
            "partly held is not fully reserved"
        );
        assert!(!balance_is_reserved(d("-10"), Some(d("-10"))));
    }

    /// Flat-and-unavailable is genuinely nothing to close. Cancelling there
    /// would reach out and kill resting orders for no reason — on a shared
    /// account, somebody else's.
    #[test]
    fn a_flat_ledger_never_triggers_a_cancel() {
        assert!(!balance_is_reserved(d("0"), Some(d("0"))));
    }

    /// #91: the ledger holds fee dust (or an unconsumed fill) while the broker
    /// holds nothing. That is not a reservation, and must not cancel the
    /// symbol's resting orders.
    #[test]
    fn a_flat_broker_is_not_a_reserved_balance() {
        assert!(!balance_is_reserved(d("0.00049875"), None));
        assert!(!balance_is_reserved(d("-3"), None));
    }

    /// The two functions have to agree, or the recovery is pointless: the
    /// reserved state must be exactly the one that yields nothing closeable,
    /// and releasing the reservation must then yield something.
    #[test]
    fn recognising_reservation_lines_up_with_finding_nothing_closeable() {
        let ledger = d("0.0005");
        assert!(balance_is_reserved(ledger, Some(d("0"))));
        assert_eq!(closeable_side_qty(ledger, d("0")), None);
        // After the cancel releases it, the same ledger closes.
        let (_, qty) = closeable_side_qty(ledger, d("0.0005")).expect("closeable once released");
        assert_eq!(qty, d("0.0005"));
    }

    #[test]
    fn fee_shave_available_below_ledger_sells_available() {
        assert_eq!(closeable_qty(d("1.0"), d("0.997")), d("0.997"));
    }
    #[test]
    fn ledger_below_available_sells_ledger() {
        assert_eq!(closeable_qty(d("2"), d("5")), d("2"));
    }
    #[test]
    fn zero_available_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("2"), d("0")), Decimal::ZERO);
    }
    #[test]
    fn negative_ledger_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("-1"), d("5")), Decimal::ZERO);
    }

    // --- closeable_side_qty: side-aware close/flatten sizing ---

    #[test]
    fn long_ledger_sells_min_of_ledger_and_available() {
        assert_eq!(closeable_side_qty(d("2"), d("5")), Some(("sell", d("2"))));
    }

    #[test]
    fn long_ledger_fee_shaved_below_available_sells_available() {
        assert_eq!(
            closeable_side_qty(d("1.0"), d("0.997")),
            Some(("sell", d("0.997")))
        );
    }

    /// `close_side` is the side `closeable_side_qty` picks, so a close priced
    /// from it before the broker is read is priced for the order it sends.
    #[test]
    fn the_ledger_side_is_the_side_the_close_sends() {
        assert_eq!(close_side(d("2")), Some("sell"));
        assert_eq!(close_side(d("-3")), Some("buy"));
        assert_eq!(close_side(Decimal::ZERO), None);
        for (ledger, avail) in [("2", "5"), ("1.0", "0.997"), ("-3", "-3"), ("-3", "-1")] {
            let (side, _) = closeable_side_qty(d(ledger), d(avail)).expect("closeable");
            assert_eq!(Some(side), close_side(d(ledger)), "ledger {ledger}");
        }
    }

    /// B4-C1. This assertion previously demanded the BUG: it required a cover
    /// of the full short even when the broker held nothing, which is what
    /// flipped a real position long on 2026-08-05.
    #[test]
    fn a_short_cover_is_clamped_to_what_the_broker_still_holds() {
        // Normal case -- broker still holds the whole short. `qty_available`
        // carries the position's sign, so the clamp compares magnitudes.
        assert_eq!(closeable_side_qty(d("-3"), d("-3")), Some(("buy", d("3"))));

        // THE BUG. The ledger still says short 3, but the broker holds nothing:
        // an earlier cover already filled and the ledger has not caught up.
        // Buying 3 here does not close a short -- it OPENS a long 3 with no
        // protective legs, which neither the risk engine (its net rule blocks a
        // sell below zero, not a buy above) nor Alpaca (no position left to
        // reserve) will stop.
        assert_eq!(closeable_side_qty(d("-3"), Decimal::ZERO), None);

        // Partially released -- cover only what is actually there.
        assert_eq!(closeable_side_qty(d("-3"), d("-1")), Some(("buy", d("1"))));
    }

    /// The invariant the clamp exists to hold: a cover can never buy more than
    /// the broker's own position, for ANY ledger/broker pair -- so it can never
    /// cross zero and open a long.
    #[test]
    fn a_short_cover_can_never_flip_the_position_long() {
        for (ledger, avail) in [
            ("-1", "-1"),
            ("-3", "0"),
            ("-3", "-1"),
            ("-5", "-5"),
            ("-0.5", "-0.25"),
            ("-100", "0"),
        ] {
            let (l, a) = (d(ledger), d(avail));
            if let Some((side, qty)) = closeable_side_qty(l, a) {
                assert_eq!(side, "buy", "a short closes by buying");
                assert!(
                    qty <= a.abs(),
                    "cover {qty} exceeds broker position {a} — would open a long"
                );
                assert!(qty <= l.abs(), "cover {qty} exceeds the ledger short {l}");
            }
        }
    }

    #[test]
    fn flat_ledger_is_nothing_closeable() {
        assert_eq!(closeable_side_qty(Decimal::ZERO, d("5")), None);
    }

    #[test]
    fn long_ledger_zero_available_is_nothing_closeable() {
        assert_eq!(closeable_side_qty(d("2"), Decimal::ZERO), None);
    }

    #[test]
    fn long_close_never_exceeds_the_ledger_boundary() {
        // A long close must never sell more than the ledger — over-selling
        // would open a short and trip the shortability gate (Task 4's
        // cross-task invariant).
        for (ledger, avail) in [
            (d("1"), d("100")),
            (d("0.5"), d("0.5")),
            (d("10"), d("9.999")),
        ] {
            if let Some((side, qty)) = closeable_side_qty(ledger, avail) {
                assert_eq!(side, "sell");
                assert!(qty <= ledger, "sell qty {qty} exceeded ledger {ledger}");
            }
        }
    }

    // --- partial_close_shortfall: the panic-sweep shortfall/dust tolerance ---

    #[test]
    fn exact_match_is_no_shortfall_for_either_asset_class() {
        assert_eq!(
            partial_close_shortfall(d("10"), d("10"), AssetClass::UsEquity),
            None
        );
        assert_eq!(
            partial_close_shortfall(d("10"), d("10"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn crypto_fee_shave_dust_within_the_fee_bound_is_not_a_reportable_shortfall() {
        // The same ~0.3% gap fee_shave_available_below_ledger_sells_available
        // pins above -- comfortably inside the ~0.50% crypto tolerance (2x
        // Alpaca's ~0.25% max crypto taker fee), the clamp working as
        // designed, not a naked position.
        assert_eq!(
            partial_close_shortfall(d("1.0"), d("0.997"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn crypto_gap_beyond_the_fee_bound_is_a_reportable_shortfall() {
        // 2% gap is well past the ~0.50% crypto tolerance -- no legitimate
        // fee shave produces this, so it must be reported.
        assert_eq!(
            partial_close_shortfall(d("10"), d("9.8"), AssetClass::Crypto),
            Some(d("0.2"))
        );
    }

    #[test]
    fn crypto_gap_exactly_at_the_tolerance_boundary_is_reported_not_forgiven() {
        // Inclusive boundary (>=): a gap sitting exactly on the tolerance
        // limit is treated as material, not silently forgiven the way the
        // old 1% tolerance's strict `>` would have let an at-the-limit gap
        // through.
        assert_eq!(
            partial_close_shortfall(d("1000"), d("995"), AssetClass::Crypto),
            Some(d("5")) // gap/target == 0.005 == crypto_dust_tolerance() exactly
        );
    }

    #[test]
    fn an_equity_gap_of_any_size_is_always_a_reportable_shortfall() {
        // US equities have no notional-order fee shave (LESSONS): the
        // legitimate gap is exactly zero, so ANY gap -- however small -- is
        // an unreleased pending_cancel hold, not dust to forgive.
        assert_eq!(
            partial_close_shortfall(d("10000"), d("9999.99"), AssetClass::UsEquity),
            Some(d("0.01"))
        );
        assert_eq!(
            partial_close_shortfall(d("1.0"), d("0.997"), AssetClass::UsEquity),
            Some(d("0.003")),
            "the exact crypto fee-shave magnitude must NOT be forgiven on equities"
        );
    }

    #[test]
    fn a_material_shortfall_is_reported_with_the_gap() {
        assert_eq!(
            partial_close_shortfall(d("10"), d("3"), AssetClass::UsEquity),
            Some(d("7"))
        );
    }

    #[test]
    fn a_short_cover_is_unclamped_and_so_never_shortfalls() {
        // closeable_side_qty buys the whole abs(net_qty) for a short cover --
        // submitted always equals target, so this is exact-match, unaffected
        // by the dust tolerance, on either asset class.
        let target = d("-3").abs();
        assert_eq!(
            partial_close_shortfall(target, d("3"), AssetClass::UsEquity),
            None
        );
        assert_eq!(
            partial_close_shortfall(target, d("3"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn zero_target_is_never_a_shortfall() {
        assert_eq!(
            partial_close_shortfall(Decimal::ZERO, d("0"), AssetClass::UsEquity),
            None
        );
    }

    #[test]
    fn submitted_exceeding_target_is_not_a_shortfall() {
        assert_eq!(
            partial_close_shortfall(d("5"), d("6"), AssetClass::UsEquity),
            None
        );
    }

    // --- naked_residual_shortfall: I9 Minor 1 -- the absolute floor ---

    #[test]
    fn an_overcounted_ledger_target_cannot_hide_a_material_residual() {
        // THE I9 MINOR 1 CASE: a ledger target of 10 against a real 0.04
        // residual is 0.4% -- comfortably under the 0.50% relative crypto
        // tolerance, and exactly what partial_close_shortfall's relative-only
        // rule would have silently forgiven. 0.04 is more than 10x the
        // largest genuine fee-shave dust seen anywhere in this file, so the
        // absolute floor must catch it regardless of the flattering ratio.
        assert_eq!(
            naked_residual_shortfall(d("0.04"), d("10"), AssetClass::Crypto),
            Some(d("0.04"))
        );
    }

    #[test]
    fn a_genuine_fee_shave_residual_at_the_observed_real_rate_is_not_flagged() {
        // 0.25% is the actual observed rate this branch's LESSONS cite
        // (Alpaca's max crypto taker fee) -- both gates must pass it: well
        // under the 0.50% relative tolerance, and the absolute residual
        // (0.0025) is a quarter of the floor.
        assert_eq!(
            naked_residual_shortfall(d("0.0025"), d("1.0"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn an_equity_residual_of_any_size_is_always_flagged() {
        // Equities get zero relative tolerance and no absolute gate --
        // ANY nonzero residual is material, ledger target notwithstanding.
        assert_eq!(
            naked_residual_shortfall(d("0.01"), d("10000"), AssetClass::UsEquity),
            Some(d("0.01"))
        );
    }

    #[test]
    fn the_unparseable_qty_parse_fallback_is_flagged_against_a_large_target() {
        // I9 MINOR 2: admin::panic::broker_positions_resolved falls back to
        // Decimal::ONE when a vendor qty won't parse, explicitly to "fail
        // toward reporting." Against a large enumerated target (>= 200) the
        // old relative-only rule let that 1 land inside tolerance and be
        // forgiven -- defeating the fallback's stated intent. The absolute
        // floor fixes it: 1 is always far past 0.01.
        assert_eq!(
            naked_residual_shortfall(Decimal::ONE, d("500"), AssetClass::Crypto),
            Some(Decimal::ONE)
        );
    }

    #[test]
    fn a_residual_within_both_gates_on_a_roughly_correct_target_is_not_flagged() {
        // The ledger target is roughly right (not over- or under-counted),
        // so the relative gate alone would already forgive this -- confirms
        // the absolute floor is additive, not a replacement that starts
        // flagging cases the old relative rule correctly forgave.
        assert_eq!(
            naked_residual_shortfall(d("0.003"), d("1.0"), AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn zero_residual_is_never_flagged_even_against_a_zero_target() {
        assert_eq!(
            naked_residual_shortfall(Decimal::ZERO, Decimal::ZERO, AssetClass::Crypto),
            None
        );
    }

    #[test]
    fn a_nonzero_residual_against_a_nonpositive_target_is_always_flagged() {
        // No legitimate target to be dust "against" -- automatically
        // material, mirroring naked_broker_positions' own "never enumerated"
        // branch.
        assert_eq!(
            naked_residual_shortfall(d("0.001"), Decimal::ZERO, AssetClass::Crypto),
            Some(d("0.001"))
        );
    }

    #[test]
    fn a_crypto_residual_at_the_relative_tolerance_boundary_but_under_the_floor_is_flagged() {
        // Inclusive boundary carried over from partial_close_shortfall: a gap
        // sitting exactly on the 0.50% relative limit is material even
        // though it is well under the absolute floor -- both gates must
        // pass, so failing either one is enough.
        assert_eq!(
            naked_residual_shortfall(d("0.005"), d("1.0"), AssetClass::Crypto),
            Some(d("0.005"))
        );
    }

    /// The measured default must leave headroom under the gate, or live is the
    /// optimistic side again. Pinned as a test because the two constants live
    /// apart and nothing else would notice them converging.
    #[test]
    fn the_offset_default_is_honoured_not_clamped() {
        // The ordering itself is a COMPILE-time assertion (see
        // OFFSET_LEAVES_HEADROOM_UNDER_GATE); what this checks is the
        // consequence -- at the defaults the clamp must not bite, or the
        // configured value would be silently capped rather than honoured.
        assert_eq!(
            clamp_offset_to_gate(
                DEFAULT_EXTENDED_OFFSET_BPS,
                DEFAULT_GATE_EXTENDED_SLIPPAGE_BPS
            ),
            Decimal::from(DEFAULT_EXTENDED_OFFSET_BPS)
        );
    }

    /// An extended-hours close crosses the spread rather than joining it. A
    /// limit resting AT the touch in a pre-market book is not an exit.
    #[test]
    fn an_extended_close_prices_through_the_touch() {
        let bid = d("100.00");
        let ask = d("100.50");
        let sell =
            extended_close_limit_px("sell", bid, ask, Decimal::from(25), max_spread()).unwrap();
        assert!(sell < bid, "a sell must price BELOW the bid, got {sell}");
        assert_eq!(sell, d("99.75"));

        let buy =
            extended_close_limit_px("buy", bid, ask, Decimal::from(25), max_spread()).unwrap();
        assert!(
            buy > ask,
            "a buy-to-cover must price ABOVE the ask, got {buy}"
        );
        // 100.50 * 1.0025 = 100.75125, rounded to the cent.
        assert_eq!(buy, d("100.75"));
    }

    /// Without a usable touch there is no honest price, and an extended-hours
    /// order has no market fallback — the broker refuses `market` out there.
    /// So the answer is None, and no close is sent at an invented level: an
    /// operator's is refused, and a service principal's queues a market order
    /// for the next open.
    #[test]
    fn no_touch_means_no_extended_price() {
        assert!(extended_close_limit_px(
            "sell",
            Decimal::ZERO,
            d("100"),
            Decimal::from(25),
            max_spread()
        )
        .is_none());
        assert!(extended_close_limit_px(
            "sell",
            d("100"),
            Decimal::ZERO,
            Decimal::from(25),
            max_spread()
        )
        .is_none());
        assert!(extended_close_limit_px(
            "hold",
            d("100"),
            d("101"),
            Decimal::from(25),
            max_spread()
        )
        .is_none());
    }

    fn max_spread() -> Decimal {
        Decimal::from(DEFAULT_EXTENDED_MAX_SPREAD_BPS)
    }

    /// F-31: a touch with a stub side is not a market. The captured IEX frame
    /// (0.01 / 335.99) priced a sell at 0.01; it now prices nothing, on either
    /// side, and so does a stub ask or a crossed stub.
    #[test]
    fn a_stub_touch_prices_no_extended_limit() {
        let off = Decimal::from(15);
        for (bid, ask) in [("0.01", "335.99"), ("335.00", "9999"), ("335.00", "0.02")] {
            for side in ["sell", "buy"] {
                assert!(
                    extended_close_limit_px(side, d(bid), d(ask), off, max_spread()).is_none(),
                    "{side} on {bid}/{ask}"
                );
            }
        }
    }

    /// The bound is inclusive: a touch exactly at it prices, one bp wider does
    /// not. 100 wide on a 10,000 ask is 100 bps.
    #[test]
    fn the_spread_bound_is_inclusive() {
        let off = Decimal::from(15);
        let bound = Decimal::from(100);
        assert!(extended_close_limit_px("sell", d("9900"), d("10000"), off, bound).is_some());
        assert!(extended_close_limit_px("sell", d("9899"), d("10000"), off, bound).is_none());
        assert_eq!(touch_spread_bps(d("9900"), d("10000")), Some(d("100")));
        assert_eq!(touch_spread_bps(d("0"), d("10000")), None);
    }

    #[test]
    fn the_spread_bound_defaults_to_500_bps_and_is_clamped() {
        assert_eq!(max_spread(), Decimal::from(500));
        assert_eq!(clamp_max_spread(0), Decimal::ONE);
        assert_eq!(clamp_max_spread(-5), Decimal::ONE);
        assert_eq!(clamp_max_spread(50_000), Decimal::from(2_000));
        assert_eq!(clamp_max_spread(250), Decimal::from(250));
    }

    /// Configuring the bound as high as it goes (an attempt to switch it off)
    /// still refuses the stub: the ceiling sits far under the stub's width.
    #[test]
    fn the_highest_bound_still_refuses_a_stub() {
        let ceiling = clamp_max_spread(i64::MAX);
        for side in ["sell", "buy"] {
            assert!(extended_close_limit_px(
                side,
                d("0.01"),
                d("335.99"),
                Decimal::from(15),
                ceiling
            )
            .is_none());
        }
    }

    /// A sub-penny touch rounds to `0.00`, which is not a price.
    #[test]
    fn a_sub_penny_touch_prices_nothing() {
        assert!(extended_close_limit_px(
            "sell",
            d("0.004"),
            d("0.004"),
            Decimal::from(15),
            max_spread()
        )
        .is_none());
    }

    proptest::proptest! {
        // Whatever touch it is given, a price comes back only from a touch
        // within the bound, and lands through the touch on the right side.
        #[test]
        fn an_extended_limit_is_priced_only_from_a_market(
            bid_cents in 0u32..2_000_000,
            ask_cents in 0u32..2_000_000,
            bound in 1i64..=2_000,
            sell in proptest::bool::ANY,
        ) {
            let (bid, ask) = (Decimal::new(bid_cents.into(), 2), Decimal::new(ask_cents.into(), 2));
            let side = if sell { "sell" } else { "buy" };
            let bound = Decimal::from(bound);
            if let Some(px) = extended_close_limit_px(side, bid, ask, Decimal::from(15), bound) {
                proptest::prop_assert!(touch_spread_bps(bid, ask).unwrap() <= bound);
                proptest::prop_assert!(px > Decimal::ZERO);
                if sell {
                    proptest::prop_assert!(px <= bid);
                } else {
                    proptest::prop_assert!(px >= ask);
                }
            }
        }
    }

    /// The invariant that keeps the backtest from being the optimistic one:
    /// the live offset may never exceed the friction the promotion gate
    /// charged on those same bars. Clamped rather than rejected, because a
    /// misconfiguration must not stop an operator closing a position.
    #[test]
    fn the_live_offset_never_exceeds_what_the_gate_charged() {
        assert_eq!(
            clamp_offset_to_gate(500, 25),
            Decimal::from(25),
            "a live offset wider than the gate's friction would be a cost the \
             backtest never saw"
        );
        // Under the ceiling it is honoured, and a nonsense value cannot invert
        // the price.
        assert_eq!(clamp_offset_to_gate(10, 25), Decimal::from(10));
        assert_eq!(clamp_offset_to_gate(-5, 25), Decimal::ZERO);
        assert_eq!(clamp_offset_to_gate(10, -1), Decimal::ZERO);
    }

    #[test]
    fn close_request_is_reduce_only_and_never_emergency() {
        let market = close_order_request("AAPL.US", "sell", d("9"), "day", None);
        assert!(market.is_reduce_only_close);
        assert!(!market.is_emergency);
        assert_eq!(market.order_type, "market");
        assert_eq!(market.qty.as_deref(), Some("9"));
        assert!(!market.extended_hours);

        let ext = close_order_request("AAPL.US", "sell", d("9"), "day", Some(d("101.5")));
        assert!(ext.is_reduce_only_close);
        assert!(!ext.is_emergency);
        assert_eq!(ext.order_type, "limit");
        assert_eq!(ext.limit_price.as_deref(), Some("101.5"));
        assert!(ext.extended_hours);
    }
}
