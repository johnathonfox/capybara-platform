//! Exit-priority evaluation: first match wins, in the order stop_loss >
//! trailing_stop > take_profit > time_stop > exit-signal (design doc §
//! Interpretation logic / Exit).

use rust_decimal::Decimal;

use crate::{checked_pct_level, Bar, ExitOverride, ExitReason, Side};

/// Per-position state the interpreter tracks, reconciled against
/// `ctx.positions` every bar (a position that disappears from `ctx` resets
/// this).
#[derive(Debug, Clone, Copy)]
pub struct PositionTrack {
    pub entry_price: Decimal,
    pub bars_held: u32,
    /// Running max close for a long position, running min close for a
    /// short — the reference point a trailing stop measures its distance
    /// from. Which direction it tracks is the caller's (`Interpreter`)
    /// responsibility; this struct just stores the value.
    pub trailing_extreme: Decimal,
    /// The legs this position's ATR resolved to at entry; empty for a spec
    /// without `exit.atr`, and for a position first seen in the context
    /// (restart), whose entry ATR is not known — that one falls back to the
    /// spec's percents, which are never nearer than the ATR legs, so the
    /// broker-held bracket placed at entry still fires first.
    pub overrides: ExitOverride,
}

/// Validated, `Decimal`-converted exit config, built once by
/// `Interpreter::new()`.
#[derive(Debug, Clone, Copy)]
pub struct ExitParams {
    pub stop_loss_pct: Decimal,
    pub take_profit_pct: Option<Decimal>,
    pub trailing_stop_pct: Option<Decimal>,
    pub time_stop_bars: Option<u32>,
    pub atr: Option<AtrParams>,
}

/// `exit.atr`, validated and `Decimal`-converted.
#[derive(Debug, Clone, Copy)]
pub struct AtrParams {
    pub period: usize,
    pub stop_loss_mult: Option<Decimal>,
    pub take_profit_mult: Option<Decimal>,
    pub trailing_stop_mult: Option<Decimal>,
}

/// How many bars the interpreter keeps for an ATR of `period`.
///
/// Wilder's ATR depends on every bar it has seen, so an unbounded one would
/// differ between a backtest started years ago and a live runner warmed with
/// a few hundred bars. A fixed window makes the value a function of the last
/// `window` bars alone, which both paths have — bot-runtime seeds 600.
pub fn atr_window(period: usize) -> usize {
    period * 4 + 1
}

/// Resolve the ATR legs for an entry decided at `close`. `None` while the ATR
/// cannot be computed (too few bars, a zero close, overflow) or is zero (a
/// window of bars that never moved would put a stop AT the entry): an ATR
/// spec does not enter without the geometry it was written for.
pub fn resolve_overrides(
    params: &ExitParams,
    atr: &AtrParams,
    atr_value: Option<Decimal>,
    close: Decimal,
) -> Option<ExitOverride> {
    let atr_value = atr_value?;
    if close <= Decimal::ZERO || atr_value <= Decimal::ZERO {
        return None;
    }
    let atr_pct = atr_value
        .checked_mul(Decimal::from(100))?
        .checked_div(close)?;
    // `Some(mult)` with no spec twin cannot reach here (`Interpreter::new`
    // refuses it); `?` keeps this total anyway.
    let leg = |mult: Option<Decimal>, bound: Option<Decimal>| -> Option<Option<Decimal>> {
        match mult {
            None => Some(None),
            Some(m) => {
                let pct = m.checked_mul(atr_pct)?;
                Some(Some(pct.min(bound?)))
            }
        }
    };
    Some(ExitOverride {
        stop_loss_pct: leg(atr.stop_loss_mult, Some(params.stop_loss_pct))?,
        take_profit_pct: leg(atr.take_profit_mult, params.take_profit_pct)?,
        trailing_stop_pct: leg(atr.trailing_stop_mult, params.trailing_stop_pct)?,
    })
}

/// First-match-wins exit priority. `exit_signal` is the bar's combined
/// exit-signal bool (per the entry rule's dual), computed by the caller.
///
/// Direction-aware per the short-geometry table: a long's stop/trailing
/// levels sit *below* their reference price (subtracted) and trigger on a
/// fall; its target sits *above* (added) and triggers on a rise. A short
/// inverts every one of those — stop/trailing sit *above* (added, trigger on
/// a rise) and target sits *below* (subtracted, triggers on a fall). Only
/// the direction of the add/subtract and the `<=`/`>=` comparison flips;
/// priority order (stop > trailing > target > time > signal) is unchanged.
pub fn evaluate_exit(
    params: &ExitParams,
    track: &PositionTrack,
    bar: &Bar,
    exit_signal: bool,
    side: Side,
) -> Option<ExitReason> {
    let stop_adds = side == Side::Short;
    let stop_loss_pct = track.overrides.stop_loss_or(params.stop_loss_pct);
    if let Some(stop_level) = checked_pct_level(track.entry_price, stop_loss_pct, stop_adds) {
        let triggered = if stop_adds {
            bar.close >= stop_level
        } else {
            bar.close <= stop_level
        };
        if triggered {
            return Some(ExitReason::StopLoss);
        }
    }

    if let Some(trailing_pct) = track.overrides.trailing_stop_or(params.trailing_stop_pct) {
        if let Some(trailing_level) =
            checked_pct_level(track.trailing_extreme, trailing_pct, stop_adds)
        {
            let triggered = if stop_adds {
                bar.close >= trailing_level
            } else {
                bar.close <= trailing_level
            };
            if triggered {
                return Some(ExitReason::TrailingStop);
            }
        }
    }

    let target_adds = side == Side::Long;
    if let Some(take_profit_pct) = track.overrides.take_profit_or(params.take_profit_pct) {
        if let Some(take_profit_level) =
            checked_pct_level(track.entry_price, take_profit_pct, target_adds)
        {
            let triggered = if target_adds {
                bar.close >= take_profit_level
            } else {
                bar.close <= take_profit_level
            };
            if triggered {
                return Some(ExitReason::TakeProfit);
            }
        }
    }

    if let Some(time_stop_bars) = params.time_stop_bars {
        if track.bars_held >= time_stop_bars {
            return Some(ExitReason::TimeStop);
        }
    }

    if exit_signal {
        return Some(ExitReason::Signal);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(close: i64) -> Bar {
        Bar {
            open: Decimal::from(close),
            high: Decimal::from(close),
            low: Decimal::from(close),
            close: Decimal::from(close),
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns: 0,
        }
    }

    fn track() -> PositionTrack {
        PositionTrack {
            entry_price: Decimal::from(100),
            bars_held: 0,
            trailing_extreme: Decimal::from(100),
            overrides: ExitOverride::default(),
        }
    }

    fn no_thresholds() -> ExitParams {
        ExitParams {
            stop_loss_pct: Decimal::from(90), // level=10, effectively unreachable in these tests
            take_profit_pct: None,
            trailing_stop_pct: None,
            time_stop_bars: None,
            atr: None,
        }
    }

    #[test]
    fn stop_loss_triggers_at_the_exact_boundary() {
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        // level = 100 * 0.95 = 95
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(95), false, Side::Long),
            Some(ExitReason::StopLoss)
        );
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(96), false, Side::Long),
            None
        );
    }

    #[test]
    fn trailing_stop_triggers_before_take_profit_and_after_stop_loss() {
        let mut params = no_thresholds();
        params.trailing_stop_pct = Some(Decimal::from(10));
        params.take_profit_pct = Some(Decimal::from(20));
        // stop_loss level=10 (unreachable); trailing_extreme=110 -> trailing
        // level = 110*0.9 = 99; take_profit level = 100*1.2 = 120.
        let mut t = track();
        t.trailing_extreme = Decimal::from(110);
        assert_eq!(
            evaluate_exit(&params, &t, &bar(99), false, Side::Long),
            Some(ExitReason::TrailingStop)
        );
    }

    #[test]
    fn take_profit_triggers_when_stop_and_trailing_dont() {
        let mut params = no_thresholds();
        params.take_profit_pct = Some(Decimal::from(20));
        // take_profit level = 100 * 1.2 = 120
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(120), false, Side::Long),
            Some(ExitReason::TakeProfit)
        );
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(119), false, Side::Long),
            None
        );
    }

    #[test]
    fn time_stop_triggers_once_bars_held_reaches_the_limit() {
        let mut params = no_thresholds();
        params.time_stop_bars = Some(5);
        let mut t = track();
        t.bars_held = 5;
        assert_eq!(
            evaluate_exit(&params, &t, &bar(100), false, Side::Long),
            Some(ExitReason::TimeStop)
        );
        t.bars_held = 4;
        assert_eq!(
            evaluate_exit(&params, &t, &bar(100), false, Side::Long),
            None
        );
    }

    #[test]
    fn exit_signal_is_the_last_priority() {
        let params = no_thresholds();
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(100), true, Side::Long),
            Some(ExitReason::Signal)
        );
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(100), false, Side::Long),
            None
        );
    }

    #[test]
    fn stop_loss_wins_over_a_simultaneous_exit_signal() {
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        // level = 95; exit_signal is also true this bar, but stop wins.
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(95), true, Side::Long),
            Some(ExitReason::StopLoss)
        );
    }

    // --- Short-direction tests: geometry inverts (short-geometry table) ---

    #[test]
    fn short_stop_loss_triggers_when_price_rises_to_the_level() {
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        // entry=100, short stop is ABOVE entry: level = 100 * 1.05 = 105.
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(105), false, Side::Short),
            Some(ExitReason::StopLoss)
        );
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(104), false, Side::Short),
            None
        );
    }

    #[test]
    fn short_take_profit_triggers_when_price_falls_to_the_level() {
        let mut params = no_thresholds();
        params.take_profit_pct = Some(Decimal::from(20));
        // entry=100, short target is BELOW entry: level = 100 * 0.8 = 80.
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(80), false, Side::Short),
            Some(ExitReason::TakeProfit)
        );
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(81), false, Side::Short),
            None
        );
    }

    #[test]
    fn short_trailing_stop_triggers_off_a_running_low_when_price_rises_back() {
        let mut params = no_thresholds();
        params.trailing_stop_pct = Some(Decimal::from(10));
        // trailing_extreme=80 (the running low) -> trailing level = 80*1.1 = 88.
        let mut t = track();
        t.trailing_extreme = Decimal::from(80);
        assert_eq!(
            evaluate_exit(&params, &t, &bar(88), false, Side::Short),
            Some(ExitReason::TrailingStop)
        );
        assert_eq!(
            evaluate_exit(&params, &t, &bar(87), false, Side::Short),
            None
        );
    }

    #[test]
    fn short_stop_loss_wins_over_a_simultaneous_take_profit_direction_mixup() {
        // Sanity check that a falling price for a short does NOT trigger the
        // (direction-flipped) stop check: stop only fires on a rise.
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(50), false, Side::Short),
            None
        );
    }

    // --- ATR legs (D2) ---

    fn atr(stop: Option<i64>, target: Option<i64>, trailing: Option<i64>) -> AtrParams {
        AtrParams {
            period: 14,
            stop_loss_mult: stop.map(Decimal::from),
            take_profit_mult: target.map(Decimal::from),
            trailing_stop_mult: trailing.map(Decimal::from),
        }
    }

    fn bounded() -> ExitParams {
        ExitParams {
            stop_loss_pct: Decimal::from(5),
            take_profit_pct: Some(Decimal::from(10)),
            trailing_stop_pct: Some(Decimal::from(8)),
            ..no_thresholds()
        }
    }

    /// ATR 1 on a close of 100 is 1%: a 2x stop is 2% (inside the 5% bound),
    /// a 15x target is 15% (outside the 10% bound, so the bound is used).
    #[test]
    fn each_atr_leg_is_the_nearer_of_its_multiple_and_its_percent() {
        let o = resolve_overrides(
            &bounded(),
            &atr(Some(2), Some(15), Some(3)),
            Some(Decimal::ONE),
            Decimal::from(100),
        )
        .unwrap();
        assert_eq!(o.stop_loss_pct, Some(Decimal::from(2)));
        assert_eq!(o.take_profit_pct, Some(Decimal::from(10)));
        assert_eq!(o.trailing_stop_pct, Some(Decimal::from(3)));
    }

    #[test]
    fn a_leg_without_a_multiple_keeps_the_spec_percent() {
        let o = resolve_overrides(
            &bounded(),
            &atr(Some(2), None, None),
            Some(Decimal::ONE),
            Decimal::from(100),
        )
        .unwrap();
        assert_eq!(o.take_profit_pct, None);
        assert_eq!(o.trailing_stop_pct, None);
        assert_eq!(
            o.take_profit_or(Some(Decimal::from(10))),
            Some(Decimal::from(10))
        );
    }

    #[test]
    fn no_legs_without_a_usable_atr() {
        let p = bounded();
        let a = atr(Some(2), None, None);
        let close = Decimal::from(100);
        assert_eq!(resolve_overrides(&p, &a, None, close), None, "not warm");
        assert_eq!(
            resolve_overrides(&p, &a, Some(Decimal::ZERO), close),
            None,
            "a zero ATR would put the stop at the entry"
        );
        assert_eq!(
            resolve_overrides(&p, &a, Some(Decimal::ONE), Decimal::ZERO),
            None,
            "a zero close"
        );
    }

    #[test]
    fn evaluate_exit_uses_the_position_s_resolved_stop() {
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        let mut t = track();
        // Without an override, 97 is above the 5% stop of 95.
        assert_eq!(
            evaluate_exit(&params, &t, &bar(97), false, Side::Long),
            None
        );
        t.overrides.stop_loss_pct = Some(Decimal::from(3));
        assert_eq!(
            evaluate_exit(&params, &t, &bar(97), false, Side::Long),
            Some(ExitReason::StopLoss)
        );
        // A short's resolved stop sits above the entry.
        assert_eq!(
            evaluate_exit(&params, &t, &bar(103), false, Side::Short),
            Some(ExitReason::StopLoss)
        );
    }

    #[test]
    fn evaluate_exit_uses_the_position_s_resolved_target_and_trailing_stop() {
        let mut t = track();
        t.overrides.take_profit_pct = Some(Decimal::from(4));
        let params = ExitParams {
            take_profit_pct: Some(Decimal::from(10)),
            ..no_thresholds()
        };
        assert_eq!(
            evaluate_exit(&params, &t, &bar(104), false, Side::Long),
            Some(ExitReason::TakeProfit)
        );

        let mut t = track();
        t.trailing_extreme = Decimal::from(120);
        t.overrides.trailing_stop_pct = Some(Decimal::from(5));
        let params = ExitParams {
            trailing_stop_pct: Some(Decimal::from(10)),
            ..no_thresholds()
        };
        // 120 * 0.95 = 114: the resolved trailing stop, not the spec's 108.
        assert_eq!(
            evaluate_exit(&params, &t, &bar(114), false, Side::Long),
            Some(ExitReason::TrailingStop)
        );
    }

    proptest::proptest! {
        /// Whatever the ATR, a resolved leg is never farther than the spec's
        /// percent: `stop_loss_pct` stays the worst case.
        #[test]
        fn a_resolved_leg_never_exceeds_its_percent_bound(
            atr_cents in 1i64..1_000_000,
            close_cents in 1i64..10_000_000,
            k in 1i64..20,
        ) {
            let p = bounded();
            let o = resolve_overrides(
                &p,
                &atr(Some(k), Some(k), Some(k)),
                Some(Decimal::new(atr_cents, 2)),
                Decimal::new(close_cents, 2),
            )
            .unwrap();
            proptest::prop_assert!(o.stop_loss_pct.unwrap() <= p.stop_loss_pct);
            proptest::prop_assert!(o.take_profit_pct.unwrap() <= p.take_profit_pct.unwrap());
            proptest::prop_assert!(o.trailing_stop_pct.unwrap() <= p.trailing_stop_pct.unwrap());
            proptest::prop_assert!(o.stop_loss_pct.unwrap() > Decimal::ZERO);
        }
    }
}
