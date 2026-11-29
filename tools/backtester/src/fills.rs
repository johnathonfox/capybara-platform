//! Resolves one queued `Intent` into a `portfolio::Fill` against the NEXT
//! bar's OHLC — the T+1 no-look-ahead boundary (CLAUDE.md / design doc).
//! Stop/take-profit/trailing LEVELS are recomputed here from the sim
//! position's own tracked entry price / trailing high (plan assumption #3)
//! — spec-engine's internal `PositionTrack`/`ExitParams` are `pub(crate)`
//! and unreachable from here; the interpreter alone decides WHETHER/WHEN an
//! exit fires (already guaranteed, since the engine calls
//! `interpreter.on_bar` directly), this module only decides WHERE within
//! the fill bar it executes.
//!
//! `resolve_enter`/`resolve_exit` are consumed by Task 5's `engine.rs`, not
//! wired into a caller yet — hence the blanket `dead_code` allow.

use contracts::spec::Exit as ExitSpec;
use rust_decimal::Decimal;
use spec_engine::{Bar, ExitOverride, ExitReason, Side};

use crate::portfolio::{Fill, SimPosition};

const BPS_DIVISOR: i64 = 10_000;
/// Fixed decimal scale sized qty is rounded to. CLAUDE.md: money is never a
/// float, and crypto positions need fractional units (e.g. 0.005 BTC) — so
/// sizing rounds to a fixed scale rather than truncating to whole shares.
const QTY_SCALE: u32 = 8;

/// Friction config, both in basis points (1 bp = 0.01%). `Decimal` (not
/// `u32`) so it composes directly with price/notional arithmetic without a
/// conversion at every call site.
#[derive(Debug, Clone, Copy)]
pub struct FillConfig {
    pub fee_bps: Decimal,
    pub slippage_bps: Decimal,
    /// Slippage to charge on a bar in the pre-market/after-hours session, for
    /// a spec that asked to trade there. `None` — the default and the only
    /// value for crypto or a regular-session spec — means `slippage_bps`
    /// applies to every bar.
    ///
    /// One number cannot be right for both sessions: extended-hours spreads
    /// are multiples of regular ones, so a figure honest at 11:00 flatters at
    /// 05:00 and a figure honest at 05:00 punishes the whole regular day. That
    /// is the objection `F-3` recorded against judging extended strategies at
    /// all, and this is the answer to it.
    pub extended_slippage_bps: Option<Decimal>,
    /// How long one bar spans: the spec's timeframe, set by `run_backtest`.
    ///
    /// A broker-held leg resolves anywhere INSIDE a bar, so whether it could
    /// have triggered is a question about the bar's whole span, not its open
    /// (`defers_to_the_regular_session`). A daily bucket opens at 00:00 UTC,
    /// outside regular hours, while most of what it holds is the regular
    /// session (`F-3`, found 2026-10-16). `0` reads the bar as the instant it
    /// opens, which is what a 1-minute bar effectively is.
    pub bar_width_ns: i64,
}

impl FillConfig {
    /// This config as it applies to a bar opening at `ts_ns`.
    ///
    /// Only an extended-session equity run has `extended_slippage_bps` set, so
    /// crypto — which trades through the same wall-clock hours without a
    /// session — is never charged the extended figure.
    ///
    /// Judged at the OPEN, unlike a broker-held leg: an entry or a runtime
    /// exit fills at the bar's open, at that instant. For a daily bar of an
    /// extended spec that is the first pre-market print, which is where the
    /// live bot's order goes out too.
    pub fn for_bar(&self, ts_ns: i64) -> FillConfig {
        let Some(extended) = self.extended_slippage_bps else {
            return *self;
        };
        if common::session::is_us_regular_hours(ts_ns) {
            *self
        } else {
            FillConfig {
                slippage_bps: extended,
                ..*self
            }
        }
    }
}

fn slip(price: Decimal, slippage_bps: Decimal, favorable_up: bool) -> Decimal {
    let factor = slippage_bps / Decimal::from(BPS_DIVISOR);
    if favorable_up {
        price * (Decimal::ONE + factor)
    } else {
        price * (Decimal::ONE - factor)
    }
}

fn fee(qty: Decimal, price: Decimal, fee_bps: Decimal) -> Decimal {
    (qty * price).abs() * fee_bps / Decimal::from(BPS_DIVISOR)
}

fn level_below(base: Decimal, pct: f64) -> Decimal {
    let pct_dec = Decimal::from_f64_retain(pct).unwrap_or(Decimal::ZERO);
    base * (Decimal::ONE - pct_dec / Decimal::from(100))
}

fn level_above(base: Decimal, pct: f64) -> Decimal {
    let pct_dec = Decimal::from_f64_retain(pct).unwrap_or(Decimal::ZERO);
    level_above_dec(base, pct_dec)
}

fn level_below_dec(base: Decimal, pct: Decimal) -> Decimal {
    base * (Decimal::ONE - pct / Decimal::from(100))
}

fn level_above_dec(base: Decimal, pct: Decimal) -> Decimal {
    base * (Decimal::ONE + pct / Decimal::from(100))
}

/// One exit leg's level from `base`: the position's ATR-resolved percent when
/// it has one (D2, already `Decimal`, from spec-engine), else the spec's own
/// percent through the same `f64` conversion as always — so a spec without
/// `exit.atr` fills at exactly the prices it did before.
fn leg_level(base: Decimal, resolved: Option<Decimal>, spec: f64, above: bool) -> Decimal {
    match (resolved, above) {
        (Some(pct), true) => level_above_dec(base, pct),
        (Some(pct), false) => level_below_dec(base, pct),
        (None, true) => level_above(base, spec),
        (None, false) => level_below(base, spec),
    }
}

/// A sell-side protective level (stop-loss/trailing-stop): gapped through if
/// `open <= level` (fills at `open` — worse for the seller than `level`);
/// else fills at `level` if `low` crossed it intrabar; else the level was
/// never reached this bar (the interpreter already decided to exit on the
/// prior bar's close, so this arm is defensive rather than expected —
/// resolves conservatively to `open` rather than panicking).
fn resolve_sell_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open <= level {
        bar.open
    } else if bar.low <= level {
        level
    } else {
        bar.open
    }
}

/// A take-profit level (also a sell, but favorable at a HIGHER price):
/// gapped through if `open >= level`; else fills at `level` if `high`
/// crossed it intrabar; else `open` (same defensive fallback as
/// `resolve_sell_level`).
fn resolve_take_profit_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open >= level {
        bar.open
    } else if bar.high >= level {
        level
    } else {
        bar.open
    }
}

/// A short's buy-side protective level (stop-loss/trailing-stop, a
/// buy-stop — short-geometry table: the level sits ABOVE the reference
/// price and triggers on a RISE): gapped through if `open >= level` (fills
/// at `open` — worse for the buyer than `level`, since covering costs
/// more); else fills at `level` if `high` crossed it intrabar; else the
/// level was never reached this bar (same defensive fallback to `open` as
/// `resolve_sell_level`). Mirror of `resolve_sell_level` with buy/sell and
/// high/low swapped.
fn resolve_buy_stop_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open >= level {
        bar.open
    } else if bar.high >= level {
        level
    } else {
        bar.open
    }
}

/// A short's take-profit level (also a buy, but favorable at a LOWER
/// price — short-geometry table: the target sits BELOW entry): gapped
/// through if `open <= level`; else fills at `level` if `low` crossed it
/// intrabar; else `open`. Mirror of `resolve_take_profit_level` with
/// buy/sell and high/low swapped.
fn resolve_buy_take_profit_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open <= level {
        bar.open
    } else if bar.low <= level {
        level
    } else {
        bar.open
    }
}

/// Resolve a queued `Enter{symbol, side, target_fraction}` against
/// `fill_bar` (bar T+1). Sizing: `qty = (target_fraction * equity) /
/// fill_price`, rounded to `QTY_SCALE` decimal places — kept FRACTIONAL,
/// never truncated to a whole share/unit, since crypto sizes (e.g. 0.005
/// BTC) would zero out under whole-unit truncation.
///
/// `side` drives three things (short-geometry table): (1) slippage direction
/// — a long entry is a BUY (adverse slippage moves the fill price UP), a
/// short entry is a SELL-to-open (adverse slippage moves it DOWN); (2) the
/// sign of the returned `qty` — negative for a short (`portfolio.rs`'s
/// short representation); (3) the cash-sufficiency check, which only applies
/// to a long (a short entry CREDITS cash — no cash is spent opening it, and
/// margin/borrow accounting is out of scope per the design doc's non-goals,
/// so there is no "cash needed to short" concept here).
///
/// `Fill::Skipped` if the sized quantity is `<= 0` or (long only) the
/// notional + fee exceeds available cash.
pub fn resolve_enter(
    symbol: &str,
    side: Side,
    target_fraction: Decimal,
    equity: Decimal,
    cash: Decimal,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Fill {
    let favorable_up = side == Side::Long;
    let fill_price = slip(fill_bar.open, config.slippage_bps, favorable_up);
    if fill_price <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "non-positive fill price".to_string(),
        };
    }
    let target_notional = target_fraction * equity;
    let qty = (target_notional / fill_price).round_dp(QTY_SCALE);
    if qty <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "sized quantity is zero".to_string(),
        };
    }
    let fee_amt = fee(qty, fill_price, config.fee_bps);
    if side == Side::Long && qty * fill_price + fee_amt > cash {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "insufficient cash".to_string(),
        };
    }
    let signed_qty = if side == Side::Short { -qty } else { qty };
    Fill::Entry {
        symbol: symbol.to_string(),
        qty: signed_qty,
        price: fill_price,
        fee: fee_amt,
        ts_ns: fill_bar.ts_ns,
    }
}

/// Resolve a queued `Intent::Buy{symbol, notional}` (a DCA fixed-notional
/// accumulating buy) against `fill_bar` (bar T+1). qty = notional / fill_price,
/// rounded to `QTY_SCALE` and kept fractional (same rationale as `resolve_enter`).
/// `Fill::Skipped` if the sized quantity is `<= 0` or notional + fee exceeds
/// available cash.
pub fn resolve_buy(
    symbol: &str,
    notional: Decimal,
    cash: Decimal,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Fill {
    let fill_price = slip(fill_bar.open, config.slippage_bps, true);
    if fill_price <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "non-positive fill price".to_string(),
        };
    }
    let qty = (notional / fill_price).round_dp(QTY_SCALE);
    if qty <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "sized quantity is zero".to_string(),
        };
    }
    let fee_amt = fee(qty, fill_price, config.fee_bps);
    if qty * fill_price + fee_amt > cash {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "insufficient cash".to_string(),
        };
    }
    Fill::Buy {
        symbol: symbol.to_string(),
        qty,
        price: fill_price,
        fee: fee_amt,
        ts_ns: fill_bar.ts_ns,
    }
}

/// Resolve a queued `Exit{symbol, reason}` (or a `Halt` flatten, which the
/// engine — Task 5 — resolves via this same function with
/// `ExitReason::Signal`) against `fill_bar` (bar T+1) and the sim
/// `position`.
///
/// Direction is read off `position.qty`'s sign (negative = short,
/// `portfolio.rs`'s short representation) rather than a separate parameter —
/// `qty` is already carried on every `SimPosition` and is authoritative.
/// Per the short-geometry table: a short's stop/trailing exit is a BUY-stop
/// (level ABOVE the reference price, worse fill = higher; adverse slippage
/// moves the price UP) and its take-profit is a BUY favorable at a LOWER
/// price — the mirror of a long's sell-side levels and downward adverse
/// slippage.
/// Is this exit carried by a BROKER-HELD order rather than one the live loop
/// places when the bar closes?
///
/// `StopLoss`, `TrailingStop` and `TakeProfit` are all legs resting at the
/// broker from the moment of entry. `Signal` and `TimeStop` are decisions the
/// runtime makes on bar close and submits itself.
///
/// The distinction only matters out of hours, and there it decides everything —
/// see [`defers_to_the_regular_session`].
fn is_broker_held_leg(reason: ExitReason) -> bool {
    matches!(
        reason,
        ExitReason::StopLoss | ExitReason::TrailingStop | ExitReason::TakeProfit
    )
}

/// Does this exit fail to fill on this bar because the broker would not have
/// executed it?
///
/// **An order without `extended_hours: true` does not execute in an extended
/// session.** A bracket's legs are placed with the entry, during regular hours,
/// and carry `extended_hours: false` — Alpaca refuses the flag on a bracket at
/// all. So in pre-market and after-hours those legs rest, live and untriggerable:
/// a stop "triggers on regular-session trades only", a trailing stop is
/// documented as not triggering outside regular hours, and a resting
/// take-profit limit is no different.
///
/// Confirmed on the account 2026-08-21: at 18:01 ET the `SOXL` bracket's legs
/// had gone `expired`/`canceled` at the 16:00 close and the re-armed standalone
/// stop sat `accepted` right through the extended session without triggering.
///
/// The stop does not vanish out there — it **defers**. Modelling it as filling
/// on an extended bar credits the strategy with a protective exit the live loop
/// could not have taken, and it does so precisely in the overnight gap an
/// extended strategy is bought for. Returning "no fill" leaves the position open
/// at its true exposure; the interpreter re-decides on the next bar and the leg
/// resolves against the regular session, which is what the broker actually does.
///
/// `Signal`/`TimeStop` are exempt: those the live loop submits itself, as an
/// explicit `extended_hours: true` limit priced through the touch
/// (`submit::http::extended_close_leg`), so they DO execute out there.
///
/// Gated on `extended_slippage_bps` being set, which is true only for an
/// extended-session EQUITY run — crypto has no session and a regular-session
/// spec never evaluates an out-of-hours bar, so both are untouched.
///
/// **A bar defers only if NONE of it is regular session** (`F-3`, found
/// 2026-10-16). This used to ask about the bar's open alone. A daily bucket
/// opens at 00:00 UTC, so every daily bar of an extended spec deferred its
/// legs: core-api's gate judged `soxl-us-c48c` v2 on three years in which no
/// stop and no take-profit ever filled (0 of 13 exits, against 23 of 40 for
/// the regular v1), while the live bot's broker-held stop fires on the first
/// regular-session print through it. An hour bar opening at 09:00 ET was
/// wrong the same way.
fn defers_to_the_regular_session(reason: ExitReason, bar_ts_ns: i64, config: &FillConfig) -> bool {
    config.extended_slippage_bps.is_some()
        && is_broker_held_leg(reason)
        && !bar_holds_regular_session(bar_ts_ns, config.bar_width_ns)
}

/// Whether any of the bar opening at `ts_ns` and spanning `width_ns` lies in
/// the US regular session. A width of 0 asks about the open alone.
fn bar_holds_regular_session(ts_ns: i64, width_ns: i64) -> bool {
    // A 1d bucket spans two Eastern dates (00:00 UTC is the evening before);
    // a week bounds anything a timeframe can be.
    const MAX_BAR_DAYS: u32 = 7;
    if width_ns <= 0 {
        return common::session::is_us_regular_hours(ts_ns);
    }
    match common::session::us_regular_secs_between(
        ts_ns,
        ts_ns.saturating_add(width_ns),
        MAX_BAR_DAYS,
    ) {
        Some(secs) => secs > 0,
        None => common::session::is_us_regular_hours(ts_ns),
    }
}

pub fn resolve_exit(
    symbol: &str,
    reason: ExitReason,
    position: &SimPosition,
    exit_spec: &ExitSpec,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Option<Fill> {
    resolve_exit_with(
        symbol,
        reason,
        position,
        exit_spec,
        &ExitOverride::default(),
        fill_bar,
        config,
    )
}

/// [`resolve_exit`] for a position whose entry resolved ATR legs
/// (`Intent::Enter::exit_override`, D2): each overridden leg fills at its
/// resolved level, every other leg at the spec's percent.
pub fn resolve_exit_with(
    symbol: &str,
    reason: ExitReason,
    position: &SimPosition,
    exit_spec: &ExitSpec,
    overrides: &ExitOverride,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Option<Fill> {
    if defers_to_the_regular_session(reason, fill_bar.ts_ns, config) {
        return None;
    }
    let is_short = position.qty < Decimal::ZERO;
    let raw_price = match reason {
        ExitReason::Signal | ExitReason::TimeStop => fill_bar.open,
        ExitReason::StopLoss => {
            let level = leg_level(
                position.avg_price,
                overrides.stop_loss_pct,
                exit_spec.stop_loss_pct,
                is_short,
            );
            if is_short {
                resolve_buy_stop_level(fill_bar, level)
            } else {
                resolve_sell_level(fill_bar, level)
            }
        }
        ExitReason::TrailingStop => {
            let pct = exit_spec
                .trailing_stop_pct
                .unwrap_or(exit_spec.stop_loss_pct);
            let level = leg_level(
                position.trailing_high,
                overrides.trailing_stop_pct,
                pct,
                is_short,
            );
            if is_short {
                resolve_buy_stop_level(fill_bar, level)
            } else {
                resolve_sell_level(fill_bar, level)
            }
        }
        ExitReason::TakeProfit => {
            let pct = exit_spec.take_profit_pct.unwrap_or(0.0);
            let level = leg_level(
                position.avg_price,
                overrides.take_profit_pct,
                pct,
                !is_short,
            );
            if is_short {
                resolve_buy_take_profit_level(fill_bar, level)
            } else {
                resolve_take_profit_level(fill_bar, level)
            }
        }
    };
    // Adverse slippage moves the exit fill AGAINST the position: down for a
    // long's sell, up for a short's buy-to-cover.
    let fill_price = slip(raw_price, config.slippage_bps, is_short);
    let fee_amt = fee(position.qty, fill_price, config.fee_bps);
    Some(Fill::Exit {
        symbol: symbol.to_string(),
        qty: position.qty,
        price: fill_price,
        fee: fee_amt,
        reason,
        ts_ns: fill_bar.ts_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frictionless() -> FillConfig {
        FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            extended_slippage_bps: None,
            bar_width_ns: 0,
        }
    }

    fn flat_bar(ts_ns: i64, open: i64, high: i64, low: i64, close: i64) -> Bar {
        Bar {
            open: Decimal::from(open),
            high: Decimal::from(high),
            low: Decimal::from(low),
            close: Decimal::from(close),
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns,
        }
    }

    // --- R7: a broker-held leg cannot trigger out of hours ---

    /// 2026-08-21 (a Friday), EDT.
    const REGULAR_BAR_NS: i64 = 1_787_320_800_000_000_000; // 10:00 ET
    const PREMARKET_BAR_NS: i64 = 1_787_313_600_000_000_000; // 08:00 ET
    const AFTERHOURS_BAR_NS: i64 = 1_787_349_600_000_000_000; // 18:00 ET

    /// The config an EXTENDED-session equity run uses. `extended_slippage_bps`
    /// being set is what marks the run as extended — crypto and regular specs
    /// leave it `None`.
    fn extended_config() -> FillConfig {
        FillConfig {
            extended_slippage_bps: Some(Decimal::from(25)),
            bar_width_ns: 0,
            ..frictionless()
        }
    }

    /// A long's stop sits at 90 (avg 100, 10%); the bar trades straight through
    /// it. In the regular session that is a fill.
    fn stop_through_bar(ts_ns: i64) -> Bar {
        flat_bar(ts_ns, 95, 95, 80, 85)
    }

    /// The finding. Alpaca refuses `extended_hours` on a bracket, so its legs
    /// carry `extended_hours: false` and do not execute in an extended session —
    /// the stop rests, live and untriggerable. Filling it here would credit the
    /// strategy with a protective exit the live loop could not have taken,
    /// exactly in the overnight gap an extended strategy is bought for.
    #[test]
    fn a_stop_does_not_fill_on_a_pre_market_bar() {
        assert_eq!(
            resolve_exit(
                "AAPL.US",
                ExitReason::StopLoss,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(PREMARKET_BAR_NS),
                &extended_config(),
            ),
            None
        );
    }

    #[test]
    fn a_stop_does_not_fill_on_an_after_hours_bar_either() {
        assert_eq!(
            resolve_exit(
                "AAPL.US",
                ExitReason::StopLoss,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(AFTERHOURS_BAR_NS),
                &extended_config(),
            ),
            None
        );
    }

    /// The control that makes the two above mean something: the SAME stop, the
    /// SAME extended-session config, on a REGULAR bar, fills. So the deferral
    /// keys on the session and not on the run being an extended one.
    #[test]
    fn the_same_stop_fills_on_a_regular_bar_of_the_same_run() {
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(10.0, None, None),
            &stop_through_bar(REGULAR_BAR_NS),
            &extended_config(),
        );
        assert!(fill.is_some(), "a regular-session stop must still fill");
    }

    /// **The no-regression test.** A regular-session spec and every crypto run
    /// leave `extended_slippage_bps` at `None`, and nothing about their fills
    /// may change. Crypto in particular trades through these same wall-clock
    /// hours with no session at all — deferring its stop would be catastrophic
    /// and completely wrong.
    #[test]
    fn a_non_extended_run_is_untouched_out_of_hours() {
        for ts in [PREMARKET_BAR_NS, AFTERHOURS_BAR_NS] {
            let fill = resolve_exit(
                "AAPL.US",
                ExitReason::StopLoss,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(ts),
                &frictionless(), // extended_slippage_bps: None
            );
            assert!(fill.is_some(), "a non-extended run must fill at any hour");
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;
    const HOUR_NS: i64 = 3_600_000_000_000;
    /// 2026-08-17 00:00 UTC, a Monday: the daily bucket holds Monday's
    /// 09:30-16:00 ET session though it opens at 20:00 ET on Sunday.
    const MONDAY_BUCKET_NS: i64 = 1_786_924_800_000_000_000;
    /// 2026-08-22 00:00 UTC, a Saturday: no regular session anywhere in it.
    const SATURDAY_BUCKET_NS: i64 = 1_787_356_800_000_000_000;
    /// 2026-08-17 13:00 UTC = 09:00 ET (EDT): the hour that reaches the open.
    const HOUR_REACHING_OPEN_NS: i64 = 1_786_971_600_000_000_000;
    /// 2026-08-17 12:00 UTC = 08:00 ET: an hour wholly in the pre-market.
    const PRE_MARKET_HOUR_NS: i64 = 1_786_968_000_000_000_000;

    fn extended_config_of_width(bar_width_ns: i64) -> FillConfig {
        FillConfig {
            bar_width_ns,
            ..extended_config()
        }
    }

    /// `F-3`, found 2026-10-16. A daily bucket opens at 00:00 UTC, outside
    /// regular hours, so asking about the open deferred EVERY daily bar's
    /// legs: the gate judged an extended daily spec on years in which no stop
    /// ever filled. The day's regular session is inside the bar, and the live
    /// broker-held stop fires there.
    #[test]
    fn a_daily_bar_holding_the_regular_session_fills_its_stop() {
        assert!(!common::session::is_us_regular_hours(MONDAY_BUCKET_NS));
        let fill = resolve_exit(
            "SOXL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(10.0, None, None),
            &stop_through_bar(MONDAY_BUCKET_NS),
            &extended_config_of_width(DAY_NS),
        );
        assert!(fill.is_some(), "a daily bar holds the regular session");
    }

    /// The control: a daily bucket with no regular session in it (a Saturday)
    /// still defers, so the rule above keys on the session and not on width.
    #[test]
    fn a_daily_bar_without_a_regular_session_still_defers() {
        assert_eq!(
            resolve_exit(
                "SOXL.US",
                ExitReason::StopLoss,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(SATURDAY_BUCKET_NS),
                &extended_config_of_width(DAY_NS),
            ),
            None
        );
    }

    /// An hour bar opening at 09:00 ET holds 09:30-10:00, so its stop fills;
    /// the 08:00 ET hour holds none of the session, so its stop defers.
    #[test]
    fn an_hour_bar_reaching_the_open_fills_and_a_pre_market_hour_defers() {
        let at = |ts| {
            resolve_exit(
                "SOXL.US",
                ExitReason::StopLoss,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(ts),
                &extended_config_of_width(HOUR_NS),
            )
        };
        assert!(at(HOUR_REACHING_OPEN_NS).is_some());
        assert_eq!(at(PRE_MARKET_HOUR_NS), None);
    }

    /// The span reaches the leg rule only: an entry or a runtime exit fills at
    /// the bar's open, so a daily extended bar's fill still pays the
    /// extended figure, charged at that pre-market instant.
    #[test]
    fn a_daily_bar_still_pays_the_extended_figure_at_its_open() {
        let cfg = FillConfig {
            slippage_bps: Decimal::from(5),
            ..extended_config_of_width(DAY_NS)
        };
        assert_eq!(
            cfg.for_bar(MONDAY_BUCKET_NS).slippage_bps,
            Decimal::from(25)
        );
    }

    /// A trailing stop is documented by the venue as not triggering outside
    /// regular hours, same as a plain stop.
    #[test]
    fn a_trailing_stop_defers_as_well() {
        assert_eq!(
            resolve_exit(
                "AAPL.US",
                ExitReason::TrailingStop,
                &position(100, 100),
                &exit_spec(10.0, None, Some(10.0)),
                &stop_through_bar(PREMARKET_BAR_NS),
                &extended_config(),
            ),
            None
        );
    }

    /// The take-profit leg defers too, and it is worth being explicit about
    /// why: the rule is not "stops do not trigger", it is that **an order
    /// without `extended_hours: true` does not execute out there at all**. A
    /// bracket's resting take-profit limit carries the flag as false exactly
    /// like its stop does.
    #[test]
    fn a_take_profit_leg_defers_too() {
        assert_eq!(
            resolve_exit(
                "AAPL.US",
                ExitReason::TakeProfit,
                &position(100, 100),
                &exit_spec(10.0, Some(10.0), None),
                &flat_bar(PREMARKET_BAR_NS, 105, 120, 105, 118),
                &extended_config(),
            ),
            None
        );
    }

    /// `Signal` and `TimeStop` are NOT deferred. Those the live loop submits
    /// itself, as an explicit `extended_hours: true` limit priced through the
    /// touch, so they really do execute out of hours — and a halt flattens with
    /// `Signal`, so deferring it would leave a halted strategy holding a
    /// position it was ordered to drop.
    #[test]
    fn a_runtime_placed_exit_still_fills_out_of_hours() {
        for reason in [ExitReason::Signal, ExitReason::TimeStop] {
            let fill = resolve_exit(
                "AAPL.US",
                reason,
                &position(100, 100),
                &exit_spec(10.0, None, None),
                &stop_through_bar(PREMARKET_BAR_NS),
                &extended_config(),
            );
            assert!(
                fill.is_some(),
                "{reason:?} is placed by the runtime and must still fill"
            );
        }
    }

    fn position(avg_price: i64, trailing_high: i64) -> SimPosition {
        SimPosition {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            avg_price: Decimal::from(avg_price),
            entry_ts_ns: 0,
            entry_fee: Decimal::ZERO,
            trailing_high: Decimal::from(trailing_high),
        }
    }

    /// A short `SimPosition` fixture: NEGATIVE qty (short-trading design
    /// doc's short representation), `trailing_low` reused as the running
    /// LOW (the field is still named `trailing_high`; see its doc comment).
    fn short_position(avg_price: i64, trailing_low: i64) -> SimPosition {
        SimPosition {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(-100),
            avg_price: Decimal::from(avg_price),
            entry_ts_ns: 0,
            entry_fee: Decimal::ZERO,
            trailing_high: Decimal::from(trailing_low),
        }
    }

    fn exit_spec(stop: f64, take_profit: Option<f64>, trailing: Option<f64>) -> ExitSpec {
        ExitSpec {
            stop_loss_pct: stop,
            take_profit_pct: take_profit,
            trailing_stop_pct: trailing,
            time_stop_bars: None,
            atr: None,
        }
    }

    #[test]
    fn resolve_enter_sizes_qty_from_target_fraction_and_equity() {
        let bar = flat_bar(1000, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Side::Long,
            Decimal::new(25, 2), // 0.25
            Decimal::from(100_000),
            Decimal::from(100_000),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(500), // 0.25 * 100_000 / 50
                price: Decimal::from(50),
                fee: Decimal::ZERO,
                ts_ns: 1000,
            }
        );
    }

    #[test]
    fn resolve_enter_skips_when_cash_is_insufficient() {
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Side::Long,
            Decimal::new(5, 1),     // 0.5
            Decimal::from(100_000), // equity used for sizing
            Decimal::from(1_000),   // but actual cash is far less
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "insufficient cash"));
    }

    #[test]
    fn resolve_enter_skips_when_sized_quantity_rounds_to_zero() {
        // target_fraction so small the notional/price rounds to 0 at 8dp.
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Side::Long,
            Decimal::new(1, 10), // 1e-10
            Decimal::from(100),
            Decimal::from(100),
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "sized quantity is zero"));
    }

    #[test]
    fn resolve_enter_sizes_fractional_qty_for_small_notional_high_price_assets() {
        // Override-driven case: 0.25 * 2000 / 100_000 = 0.005 (e.g. a
        // fractional BTC position). Whole-share truncation would zero this
        // out; fractional sizing must preserve it.
        let bar = flat_bar(0, 100_000, 100_000, 100_000, 100_000);
        let fill = resolve_enter(
            "BTC-USD.X",
            Side::Long,
            Decimal::new(25, 2), // 0.25
            Decimal::from(2000),
            Decimal::from(2000),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "BTC-USD.X".to_string(),
                qty: Decimal::new(5, 3), // 0.005
                price: Decimal::from(100_000),
                fee: Decimal::ZERO,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_enter_applies_slippage_up_and_fee_on_notional() {
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            extended_slippage_bps: None,
            bar_width_ns: 0,
            fee_bps: Decimal::from(50),       // 0.5%
            slippage_bps: Decimal::from(100), // 1%
        };
        let fill = resolve_enter(
            "AAPL.US",
            Side::Long,
            Decimal::ONE,
            Decimal::from(1010),
            Decimal::from(2000),
            &bar,
            &config,
        );
        // fill_price = 100 * 1.01 = 101; qty = round(1010/101, 8) = 10;
        // fee = 10*101*0.005 = 5.05
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(10),
                price: Decimal::from(101),
                fee: Decimal::new(505, 2),
                ts_ns: 0,
            }
        );
    }

    // --- Short-entry tests (short-trading design doc) ---

    #[test]
    fn resolve_enter_for_a_short_sizes_a_negative_qty() {
        let bar = flat_bar(1000, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Side::Short,
            Decimal::new(25, 2), // 0.25
            Decimal::from(100_000),
            Decimal::from(100_000),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-500), // -(0.25 * 100_000 / 50): NEGATIVE for a short
                price: Decimal::from(50),
                fee: Decimal::ZERO,
                ts_ns: 1000,
            }
        );
    }

    #[test]
    fn resolve_enter_for_a_short_applies_slippage_downward_not_upward() {
        // A short entry is a sell-to-open: adverse slippage moves the fill
        // price DOWN (worse for the seller), not up like a long's buy entry.
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            extended_slippage_bps: None,
            bar_width_ns: 0,
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::from(100), // 1%
        };
        let fill = resolve_enter(
            "AAPL.US",
            Side::Short,
            Decimal::ONE,
            Decimal::from(9900),
            Decimal::from(9900),
            &bar,
            &config,
        );
        // fill_price = 100 * 0.99 = 99 (down, not 101 up)
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100), // 9900/99 = 100
                price: Decimal::from(99),
                fee: Decimal::ZERO,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_enter_for_a_short_never_skips_on_insufficient_cash() {
        // No margin/borrow accounting (design doc non-goal): a short entry
        // credits cash rather than spending it, so the cash-sufficiency
        // check (which exists only to protect a long's notional spend) does
        // not apply.
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Side::Short,
            Decimal::new(5, 1),       // 0.5
            Decimal::from(1_000_000), // equity used for sizing (large notional)
            Decimal::from(1),         // cash is nearly zero
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Entry { .. }));
    }

    #[test]
    fn resolve_buy_sizes_qty_from_notional_and_fill_price() {
        let bar = flat_bar(1000, 50, 50, 50, 50);
        let fill = resolve_buy(
            "BTC-USD.X",
            Decimal::from(1200),
            Decimal::from(100_000),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Buy {
                symbol: "BTC-USD.X".to_string(),
                qty: Decimal::from(24), // 1200 / 50
                price: Decimal::from(50),
                fee: Decimal::ZERO,
                ts_ns: 1000,
            }
        );
    }

    #[test]
    fn resolve_buy_skips_when_cash_is_insufficient() {
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_buy(
            "BTC-USD.X",
            Decimal::from(1200),
            Decimal::from(100), // far less than 1200
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "insufficient cash"));
    }

    #[test]
    fn resolve_buy_skips_when_sized_quantity_rounds_to_zero() {
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_buy(
            "BTC-USD.X",
            Decimal::new(1, 10), // 1e-10 notional
            Decimal::from(100),
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "sized quantity is zero"));
    }

    #[test]
    fn resolve_exit_signal_and_time_stop_fill_at_open() {
        let bar = flat_bar(2000, 97, 99, 96, 98);
        let pos = position(100, 100);
        for reason in [ExitReason::Signal, ExitReason::TimeStop] {
            let fill = resolve_exit(
                "AAPL.US",
                reason,
                &pos,
                &exit_spec(5.0, None, None),
                &bar,
                &frictionless(),
            )
            .unwrap();
            assert_eq!(
                fill,
                Fill::Exit {
                    symbol: "AAPL.US".to_string(),
                    qty: Decimal::from(100),
                    price: Decimal::from(97),
                    fee: Decimal::ZERO,
                    reason,
                    ts_ns: 2000,
                }
            );
        }
    }

    #[test]
    fn resolve_exit_stop_loss_gaps_through_and_fills_at_open() {
        // entry 100, 5% stop -> level 95; bar opens below the level.
        let bar = flat_bar(0, 90, 92, 88, 91);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(90),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    fn exit_price(fill: Option<Fill>) -> Decimal {
        match fill {
            Some(Fill::Exit { price, .. }) => price,
            other => panic!("expected an exit fill, got {other:?}"),
        }
    }

    /// D2: a position whose entry resolved ATR legs fills each leg at its own
    /// level — here a 3% stop (97) where the spec's 5% would be 95, a 4%
    /// target (104) and a 2% trailing stop off a high of 110 (107.8).
    #[test]
    fn resolve_exit_with_fills_each_resolved_leg_at_its_own_level() {
        let overrides = ExitOverride {
            stop_loss_pct: Some(Decimal::from(3)),
            take_profit_pct: Some(Decimal::from(4)),
            trailing_stop_pct: Some(Decimal::from(2)),
        };
        let spec = exit_spec(5.0, Some(10.0), Some(8.0));
        let fill = |reason, pos: &SimPosition, bar: &Bar| {
            exit_price(resolve_exit_with(
                "AAPL.US",
                reason,
                pos,
                &spec,
                &overrides,
                bar,
                &frictionless(),
            ))
        };
        let wide = flat_bar(0, 100, 120, 80, 100);
        assert_eq!(
            fill(ExitReason::StopLoss, &position(100, 100), &wide),
            Decimal::from(97)
        );
        assert_eq!(
            fill(ExitReason::TakeProfit, &position(100, 100), &wide),
            Decimal::from(104)
        );
        assert_eq!(
            // Opens above the trailing level and trades down through it.
            fill(
                ExitReason::TrailingStop,
                &position(100, 110),
                &flat_bar(0, 109, 110, 100, 101)
            ),
            Decimal::new(1078, 1)
        );
        // A short's resolved stop sits above its entry.
        assert_eq!(
            fill(ExitReason::StopLoss, &short_position(100, 100), &wide),
            Decimal::from(103)
        );
    }

    /// No override: `resolve_exit_with` is `resolve_exit` exactly, so a spec
    /// without `exit.atr` fills where it always did.
    #[test]
    fn resolve_exit_with_no_override_is_resolve_exit() {
        let spec = exit_spec(5.0, Some(10.0), Some(8.0));
        let bar = flat_bar(0, 100, 120, 80, 100);
        for reason in [
            ExitReason::StopLoss,
            ExitReason::TakeProfit,
            ExitReason::TrailingStop,
            ExitReason::Signal,
            ExitReason::TimeStop,
        ] {
            let pos = position(100, 110);
            assert_eq!(
                resolve_exit_with(
                    "AAPL.US",
                    reason,
                    &pos,
                    &spec,
                    &ExitOverride::default(),
                    &bar,
                    &frictionless()
                ),
                resolve_exit("AAPL.US", reason, &pos, &spec, &bar, &frictionless()),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn resolve_exit_stop_loss_crosses_intrabar_and_fills_at_the_level() {
        // level = 95; open(97) is above it, but low(93) crosses it.
        let bar = flat_bar(0, 97, 98, 93, 96);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(95),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_stop_loss_never_crossed_falls_back_to_open() {
        // level = 95; neither open(97) nor low(96) reach it.
        let bar = flat_bar(0, 97, 99, 96, 98);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(97),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_trailing_stop_uses_trailing_high_not_avg_price() {
        // avg_price=100 but trailing_high=120, 5% trailing -> level=114.
        // Correct: level_below(120, 5.0) = 114
        // Wrong (if using avg_price): level_below(100, 5.0) = 95
        // With open=116, high=117, low=113:
        // - Correct (level=114): open(116) not <= 114, but low(113) <= 114 -> intrabar fill at 114
        // - Wrong (level=95): open(116) not <= 95, and low(113) not <= 95 -> gap past -> fill at open 116
        let bar = flat_bar(0, 116, 117, 113, 115);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::TrailingStop,
            &position(100, 120),
            &exit_spec(5.0, None, Some(5.0)),
            &bar,
            &frictionless(),
        )
        .unwrap();
        // open(116) > level(114), but low(113) crosses it -> intrabar fill at level.
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(114),
                fee: Decimal::ZERO,
                reason: ExitReason::TrailingStop,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_take_profit_is_symmetric_with_stop_loss() {
        // entry 100, 10% take profit -> level 110.
        let gap_bar = flat_bar(0, 115, 116, 114, 115);
        let gap_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &position(100, 100),
            &exit_spec(5.0, Some(10.0), None),
            &gap_bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            gap_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(115),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );

        let intrabar_bar = flat_bar(0, 105, 112, 104, 108);
        let intrabar_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &position(100, 100),
            &exit_spec(5.0, Some(10.0), None),
            &intrabar_bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            intrabar_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(110),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_applies_adverse_slippage_and_fee() {
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            extended_slippage_bps: None,
            bar_width_ns: 0,
            fee_bps: Decimal::from(50),
            slippage_bps: Decimal::from(100),
        };
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::Signal,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &config,
        )
        .unwrap();
        // fill_price = 100 * 0.99 = 99; fee = 100*99*0.005 = 49.5
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(99),
                fee: Decimal::new(495, 1),
                reason: ExitReason::Signal,
                ts_ns: 0,
            }
        );
    }

    // --- Short-exit tests (short-trading design doc: geometry inverts —
    // stop/trailing are a BUY-stop (worse fill = HIGHER price, triggers on a
    // RISE), take-profit is a BUY favorable at a LOWER price. `is_short` is
    // derived from the `SimPosition`'s own (negative) `qty`, not a separate
    // parameter — these tests use `short_position`, whose qty is -100.) ---

    #[test]
    fn resolve_exit_short_stop_loss_gaps_through_and_fills_at_open() {
        // entry 100, 5% stop -> level 105 (ABOVE entry for a short); bar
        // opens above the level.
        let bar = flat_bar(0, 110, 112, 108, 109);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &short_position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100), // echoes the short's negative qty
                price: Decimal::from(110),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_short_stop_loss_crosses_intrabar_and_fills_at_the_level() {
        // level = 105; open(103) is below it, but high(107) crosses it.
        let bar = flat_bar(0, 103, 107, 102, 104);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &short_position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(105),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_short_stop_loss_never_crossed_falls_back_to_open() {
        // level = 105; neither open(103) nor high(104) reach it.
        let bar = flat_bar(0, 103, 104, 102, 103);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &short_position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(103),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_short_trailing_stop_uses_the_running_low_not_avg_price() {
        // avg_price=100 but the running low (trailing_high field, short
        // semantics) is 80; 5% trailing -> level = 80*1.05 = 84.
        // Wrong (if using avg_price): level_above(100, 5.0) = 105.
        let bar = flat_bar(0, 82, 85, 81, 83);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::TrailingStop,
            &short_position(100, 80),
            &exit_spec(5.0, None, Some(5.0)),
            &bar,
            &frictionless(),
        )
        .unwrap();
        // open(82) < level(84), but high(85) crosses it -> intrabar fill at level.
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(84),
                fee: Decimal::ZERO,
                reason: ExitReason::TrailingStop,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_short_take_profit_is_symmetric_with_stop_loss() {
        // entry 100, 20% take profit -> level 80 (BELOW entry for a short).
        let gap_bar = flat_bar(0, 75, 76, 74, 75);
        let gap_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &short_position(100, 100),
            &exit_spec(5.0, Some(20.0), None),
            &gap_bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            gap_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(75),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );

        let intrabar_bar = flat_bar(0, 95, 96, 79, 90);
        let intrabar_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &short_position(100, 100),
            &exit_spec(5.0, Some(20.0), None),
            &intrabar_bar,
            &frictionless(),
        )
        .unwrap();
        assert_eq!(
            intrabar_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(80),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_short_applies_adverse_slippage_upward_not_downward() {
        // Covering a short is a BUY: adverse slippage moves the fill price
        // UP (paying more to cover), the mirror of a long exit's downward
        // adverse slippage.
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            extended_slippage_bps: None,
            bar_width_ns: 0,
            fee_bps: Decimal::from(50),
            slippage_bps: Decimal::from(100),
        };
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::Signal,
            &short_position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &config,
        )
        .unwrap();
        // fill_price = 100 * 1.01 = 101; fee = |−100*101|*0.005 = 50.5
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(-100),
                price: Decimal::from(101),
                fee: Decimal::new(505, 1),
                reason: ExitReason::Signal,
                ts_ns: 0,
            }
        );
    }

    /// Extended-hours bars are charged the wider figure; regular-hours bars on
    /// the same run are not. One knob for both was the objection `F-3` raised
    /// against judging these strategies at all.
    #[test]
    fn extended_bars_pay_the_extended_slippage() {
        let cfg = FillConfig {
            fee_bps: Decimal::from(5),
            slippage_bps: Decimal::from(5),
            extended_slippage_bps: Some(Decimal::from(40)),
            bar_width_ns: 0,
        };
        // 2026-08-17 is a Monday. 07:00 ET = 11:00 UTC (EDT), pre-market.
        let pre_market = 1_786_964_400_000_000_000i64;
        // 14:00 ET = 18:00 UTC, regular session.
        let regular = 1_786_989_600_000_000_000i64;
        assert!(common::session::is_us_extended_hours(pre_market));
        assert!(!common::session::is_us_regular_hours(pre_market));
        assert!(common::session::is_us_regular_hours(regular));

        assert_eq!(cfg.for_bar(pre_market).slippage_bps, Decimal::from(40));
        assert_eq!(cfg.for_bar(regular).slippage_bps, Decimal::from(5));
        // Fees are not per-session; only the spread is.
        assert_eq!(cfg.for_bar(pre_market).fee_bps, Decimal::from(5));
    }

    /// A regular-session spec, and every crypto spec, carry `None` — so a
    /// configured extended figure can never reach them. Crypto matters here:
    /// it trades through the same wall-clock hours with no session at all, and
    /// charging it an equity extended-hours spread would be nonsense.
    #[test]
    fn without_an_extended_figure_every_bar_pays_the_same() {
        let cfg = FillConfig {
            fee_bps: Decimal::from(5),
            slippage_bps: Decimal::from(5),
            extended_slippage_bps: None,
            bar_width_ns: 0,
        };
        for ts in [1_786_964_400_000_000_000i64, 1_786_989_600_000_000_000i64] {
            assert_eq!(cfg.for_bar(ts).slippage_bps, Decimal::from(5));
        }
    }
}
