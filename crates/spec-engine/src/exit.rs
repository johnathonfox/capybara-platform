//! Exit-priority evaluation: first match wins, in the order stop_loss >
//! trailing_stop > take_profit > time_stop > exit-signal (design doc §
//! Interpretation logic / Exit).

use rust_decimal::Decimal;

use crate::{checked_pct_level, Bar, ExitReason};

/// Per-position state the interpreter tracks, reconciled against
/// `ctx.positions` every bar (a position that disappears from `ctx` resets
/// this).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct PositionTrack {
    pub entry_price: Decimal,
    pub bars_held: u32,
    pub trailing_high: Decimal,
}

/// Validated, `Decimal`-converted exit config, built once by
/// `Interpreter::new()`.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct ExitParams {
    pub stop_loss_pct: Decimal,
    pub take_profit_pct: Option<Decimal>,
    pub trailing_stop_pct: Option<Decimal>,
    pub time_stop_bars: Option<u32>,
}

/// First-match-wins exit priority. `exit_signal` is the bar's combined
/// exit-signal bool (per the entry rule's dual), computed by the caller.
#[allow(dead_code)]
pub fn evaluate_exit(
    params: &ExitParams,
    track: &PositionTrack,
    bar: &Bar,
    exit_signal: bool,
) -> Option<ExitReason> {
    if let Some(stop_level) = checked_pct_level(track.entry_price, params.stop_loss_pct, false) {
        if bar.close <= stop_level {
            return Some(ExitReason::StopLoss);
        }
    }

    if let Some(trailing_pct) = params.trailing_stop_pct {
        if let Some(trailing_level) = checked_pct_level(track.trailing_high, trailing_pct, false) {
            if bar.close <= trailing_level {
                return Some(ExitReason::TrailingStop);
            }
        }
    }

    if let Some(take_profit_pct) = params.take_profit_pct {
        if let Some(take_profit_level) = checked_pct_level(track.entry_price, take_profit_pct, true)
        {
            if bar.close >= take_profit_level {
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
            volume: Decimal::ZERO,
            ts_ns: 0,
        }
    }

    fn track() -> PositionTrack {
        PositionTrack {
            entry_price: Decimal::from(100),
            bars_held: 0,
            trailing_high: Decimal::from(100),
        }
    }

    fn no_thresholds() -> ExitParams {
        ExitParams {
            stop_loss_pct: Decimal::from(90), // level=10, effectively unreachable in these tests
            take_profit_pct: None,
            trailing_stop_pct: None,
            time_stop_bars: None,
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
            evaluate_exit(&params, &track(), &bar(95), false),
            Some(ExitReason::StopLoss)
        );
        assert_eq!(evaluate_exit(&params, &track(), &bar(96), false), None);
    }

    #[test]
    fn trailing_stop_triggers_before_take_profit_and_after_stop_loss() {
        let mut params = no_thresholds();
        params.trailing_stop_pct = Some(Decimal::from(10));
        params.take_profit_pct = Some(Decimal::from(20));
        // stop_loss level=10 (unreachable); trailing_high=110 -> trailing
        // level = 110*0.9 = 99; take_profit level = 100*1.2 = 120.
        let mut t = track();
        t.trailing_high = Decimal::from(110);
        assert_eq!(
            evaluate_exit(&params, &t, &bar(99), false),
            Some(ExitReason::TrailingStop)
        );
    }

    #[test]
    fn take_profit_triggers_when_stop_and_trailing_dont() {
        let mut params = no_thresholds();
        params.take_profit_pct = Some(Decimal::from(20));
        // take_profit level = 100 * 1.2 = 120
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(120), false),
            Some(ExitReason::TakeProfit)
        );
        assert_eq!(evaluate_exit(&params, &track(), &bar(119), false), None);
    }

    #[test]
    fn time_stop_triggers_once_bars_held_reaches_the_limit() {
        let mut params = no_thresholds();
        params.time_stop_bars = Some(5);
        let mut t = track();
        t.bars_held = 5;
        assert_eq!(
            evaluate_exit(&params, &t, &bar(100), false),
            Some(ExitReason::TimeStop)
        );
        t.bars_held = 4;
        assert_eq!(evaluate_exit(&params, &t, &bar(100), false), None);
    }

    #[test]
    fn exit_signal_is_the_last_priority() {
        let params = no_thresholds();
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(100), true),
            Some(ExitReason::Signal)
        );
        assert_eq!(evaluate_exit(&params, &track(), &bar(100), false), None);
    }

    #[test]
    fn stop_loss_wins_over_a_simultaneous_exit_signal() {
        let params = ExitParams {
            stop_loss_pct: Decimal::from(5),
            ..no_thresholds()
        };
        // level = 95; exit_signal is also true this bar, but stop wins.
        assert_eq!(
            evaluate_exit(&params, &track(), &bar(95), true),
            Some(ExitReason::StopLoss)
        );
    }
}
