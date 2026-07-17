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
use spec_engine::{Bar, ExitReason};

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
    base * (Decimal::ONE + pct_dec / Decimal::from(100))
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

/// Resolve a queued `Enter{symbol, target_fraction}` against `fill_bar`
/// (bar T+1). Sizing: `qty = (target_fraction * equity) / fill_price`,
/// rounded to `QTY_SCALE` decimal places — kept FRACTIONAL, never truncated
/// to a whole share/unit, since crypto sizes (e.g. 0.005 BTC) would zero
/// out under whole-unit truncation. `Fill::Skipped` if the sized quantity is
/// `<= 0` or the notional + fee exceeds available cash.
pub fn resolve_enter(
    symbol: &str,
    target_fraction: Decimal,
    equity: Decimal,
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
    let target_notional = target_fraction * equity;
    let qty = (target_notional / fill_price).round_dp(QTY_SCALE);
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
    Fill::Entry {
        symbol: symbol.to_string(),
        qty,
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
pub fn resolve_exit(
    symbol: &str,
    reason: ExitReason,
    position: &SimPosition,
    exit_spec: &ExitSpec,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Fill {
    let raw_price = match reason {
        ExitReason::Signal | ExitReason::TimeStop => fill_bar.open,
        ExitReason::StopLoss => resolve_sell_level(
            fill_bar,
            level_below(position.avg_price, exit_spec.stop_loss_pct),
        ),
        ExitReason::TrailingStop => {
            let pct = exit_spec
                .trailing_stop_pct
                .unwrap_or(exit_spec.stop_loss_pct);
            resolve_sell_level(fill_bar, level_below(position.trailing_high, pct))
        }
        ExitReason::TakeProfit => {
            let pct = exit_spec.take_profit_pct.unwrap_or(0.0);
            resolve_take_profit_level(fill_bar, level_above(position.avg_price, pct))
        }
    };
    let fill_price = slip(raw_price, config.slippage_bps, false);
    let fee_amt = fee(position.qty, fill_price, config.fee_bps);
    Fill::Exit {
        symbol: symbol.to_string(),
        qty: position.qty,
        price: fill_price,
        fee: fee_amt,
        reason,
        ts_ns: fill_bar.ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frictionless() -> FillConfig {
        FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        }
    }

    fn flat_bar(ts_ns: i64, open: i64, high: i64, low: i64, close: i64) -> Bar {
        Bar {
            open: Decimal::from(open),
            high: Decimal::from(high),
            low: Decimal::from(low),
            close: Decimal::from(close),
            volume: Decimal::ZERO,
            ts_ns,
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

    fn exit_spec(stop: f64, take_profit: Option<f64>, trailing: Option<f64>) -> ExitSpec {
        ExitSpec {
            stop_loss_pct: stop,
            take_profit_pct: take_profit,
            trailing_stop_pct: trailing,
            time_stop_bars: None,
        }
    }

    #[test]
    fn resolve_enter_sizes_qty_from_target_fraction_and_equity() {
        let bar = flat_bar(1000, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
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
            fee_bps: Decimal::from(50),       // 0.5%
            slippage_bps: Decimal::from(100), // 1%
        };
        let fill = resolve_enter(
            "AAPL.US",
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
            );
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
        );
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
        );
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
        );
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
        );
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
        );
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
        );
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
        );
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
}
