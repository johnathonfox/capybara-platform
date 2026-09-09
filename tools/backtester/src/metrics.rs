//! Report metrics computed from the equity curve + trade log, all Decimal.
//! Every formula is div-by-zero-guarded (a flat or single-point curve, or
//! an empty trade log, returns 0 — never panics or produces NaN). Sharpe's
//! mean/population-stddev is reimplemented directly here rather than reused
//! from spec-engine's `RollingStats` (which is `pub(crate)` there).

use rust_decimal::{Decimal, MathematicalOps};
use serde::Serialize;

use spec_engine::ExitReason;

use crate::engine::EquityPoint;
use crate::portfolio::Trade;

/// How each closed trade ended, tallied by reason.
///
/// `Trade` has always carried its `ExitReason`; nothing aggregated it, so the
/// question "is the time stop actually binding, or is it decoration?" could
/// not be answered from a stored report — only guessed at from the trade
/// count. A named field per variant rather than a map: the JSON keys are then
/// fixed, a reason that never fired reads as an explicit `0` instead of a
/// missing key, and `Default` gives the all-zero row that older reports
/// deserialize to.
///
/// Reasons are mutually exclusive and evaluated in priority order (stop_loss >
/// trailing_stop > take_profit > time_stop > signal — see
/// `spec_engine::exit`), so these sum to `num_trades` for any run where every
/// position closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ExitCounts {
    pub stop_loss: u32,
    pub trailing_stop: u32,
    pub take_profit: u32,
    pub time_stop: u32,
    pub signal: u32,
}

impl ExitCounts {
    pub fn tally(trades: &[Trade]) -> Self {
        let mut c = Self::default();
        for t in trades {
            match t.reason {
                ExitReason::StopLoss => c.stop_loss += 1,
                ExitReason::TrailingStop => c.trailing_stop += 1,
                ExitReason::TakeProfit => c.take_profit += 1,
                ExitReason::TimeStop => c.time_stop += 1,
                ExitReason::Signal => c.signal += 1,
            }
        }
        c
    }

    /// Total tallied — equals `num_trades` when every position closed.
    pub fn total(&self) -> u32 {
        self.stop_loss + self.trailing_stop + self.take_profit + self.time_stop + self.signal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Metrics {
    pub total_return_pct: Decimal,
    pub cagr_pct: Decimal,
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub num_trades: u32,
    pub win_rate_pct: Decimal,
    pub avg_win: Decimal,
    pub avg_loss: Decimal,
    pub exits: ExitCounts,
}

const NS_PER_YEAR: i64 = 365 * 86_400 * 1_000_000_000;

pub fn compute(starting_capital: Decimal, curve: &[EquityPoint], trades: &[Trade]) -> Metrics {
    let final_equity = curve.last().map(|p| p.equity).unwrap_or(starting_capital);
    Metrics {
        total_return_pct: total_return_pct(starting_capital, final_equity),
        cagr_pct: cagr_pct(starting_capital, final_equity, curve),
        sharpe: sharpe(curve),
        max_drawdown_pct: max_drawdown_pct(curve),
        num_trades: trades.len() as u32,
        win_rate_pct: win_rate_pct(trades),
        avg_win: avg_win(trades),
        avg_loss: avg_loss(trades),
        exits: ExitCounts::tally(trades),
    }
}

fn total_return_pct(start: Decimal, end: Decimal) -> Decimal {
    if start.is_zero() {
        return Decimal::ZERO;
    }
    (end - start) / start * Decimal::from(100)
}

fn cagr_pct(start: Decimal, end: Decimal, curve: &[EquityPoint]) -> Decimal {
    if start <= Decimal::ZERO || end <= Decimal::ZERO || curve.len() < 2 {
        return Decimal::ZERO;
    }
    let span_ns = curve.last().unwrap().ts_ns - curve.first().unwrap().ts_ns;
    if span_ns <= 0 {
        return Decimal::ZERO;
    }
    let years = Decimal::from(span_ns) / Decimal::from(NS_PER_YEAR);
    if years <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let exponent = match Decimal::ONE.checked_div(years) {
        Some(e) => e,
        None => return Decimal::ZERO,
    };
    let ratio = end / start;
    let growth = match ratio.checked_powd(exponent) {
        Some(g) => g,
        None => return Decimal::ZERO,
    };
    (growth - Decimal::ONE) * Decimal::from(100)
}

/// Per-bar simple returns' mean / population-stddev, annualized by the
/// curve's average bar-to-bar interval.
fn sharpe(curve: &[EquityPoint]) -> Decimal {
    if curve.len() < 3 {
        return Decimal::ZERO;
    }
    let mut returns: Vec<Decimal> = Vec::with_capacity(curve.len() - 1);
    for pair in curve.windows(2) {
        let (prev, next) = (pair[0].equity, pair[1].equity);
        if prev.is_zero() {
            continue;
        }
        returns.push((next - prev) / prev);
    }
    if returns.len() < 2 {
        return Decimal::ZERO;
    }
    let n = Decimal::from(returns.len() as u64);
    let sum: Decimal = returns.iter().fold(Decimal::ZERO, |acc, r| acc + *r);
    let mean = sum / n;
    let variance_sum: Decimal = returns.iter().fold(Decimal::ZERO, |acc, r| {
        let deviation = *r - mean;
        acc + deviation * deviation
    });
    let variance = variance_sum / n;
    let stddev = match variance.sqrt() {
        Some(s) => s,
        None => return Decimal::ZERO,
    };
    if stddev.is_zero() {
        return Decimal::ZERO;
    }

    let total_span_ns = curve.last().unwrap().ts_ns - curve.first().unwrap().ts_ns;
    if total_span_ns <= 0 {
        return Decimal::ZERO;
    }
    let avg_interval_ns = Decimal::from(total_span_ns) / Decimal::from((curve.len() - 1) as u64);
    if avg_interval_ns <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let bars_per_year = Decimal::from(NS_PER_YEAR) / avg_interval_ns;
    let annualization = match bars_per_year.sqrt() {
        Some(a) => a,
        None => return Decimal::ZERO,
    };
    (mean / stddev) * annualization
}

fn max_drawdown_pct(curve: &[EquityPoint]) -> Decimal {
    let mut peak = match curve.first() {
        Some(p) => p.equity,
        None => return Decimal::ZERO,
    };
    let mut max_dd = Decimal::ZERO;
    for point in curve {
        if point.equity > peak {
            peak = point.equity;
        }
        if peak > Decimal::ZERO {
            let dd = (peak - point.equity) / peak * Decimal::from(100);
            if dd > max_dd {
                max_dd = dd;
            }
        }
    }
    max_dd
}

fn win_rate_pct(trades: &[Trade]) -> Decimal {
    if trades.is_empty() {
        return Decimal::ZERO;
    }
    let wins = trades.iter().filter(|t| t.pnl > Decimal::ZERO).count();
    Decimal::from(wins as u64) / Decimal::from(trades.len() as u64) * Decimal::from(100)
}

fn avg_win(trades: &[Trade]) -> Decimal {
    let wins: Vec<Decimal> = trades
        .iter()
        .filter(|t| t.pnl > Decimal::ZERO)
        .map(|t| t.pnl)
        .collect();
    if wins.is_empty() {
        return Decimal::ZERO;
    }
    wins.iter().fold(Decimal::ZERO, |acc, v| acc + *v) / Decimal::from(wins.len() as u64)
}

fn avg_loss(trades: &[Trade]) -> Decimal {
    let losses: Vec<Decimal> = trades
        .iter()
        .filter(|t| t.pnl < Decimal::ZERO)
        .map(|t| t.pnl)
        .collect();
    if losses.is_empty() {
        return Decimal::ZERO;
    }
    losses.iter().fold(Decimal::ZERO, |acc, v| acc + *v) / Decimal::from(losses.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spec_engine::ExitReason;

    fn point(ts_ns: i64, equity: i64) -> EquityPoint {
        EquityPoint {
            ts_ns,
            equity: Decimal::from(equity),
        }
    }

    fn trade_with(pnl: Decimal, reason: ExitReason) -> Trade {
        Trade {
            reason,
            ..trade(pnl)
        }
    }

    /// The question this field exists to answer: given a spec with a time
    /// stop, is the clock actually the exit, or is it decoration? A tally by
    /// reason answers it from a stored report; `num_trades` alone cannot.
    #[test]
    fn exits_are_tallied_per_reason_and_sum_to_the_trade_count() {
        let trades = vec![
            trade_with(Decimal::ONE, ExitReason::TimeStop),
            trade_with(Decimal::ONE, ExitReason::TimeStop),
            trade_with(Decimal::ONE, ExitReason::TimeStop),
            trade_with(Decimal::ONE, ExitReason::TakeProfit),
            trade_with(-Decimal::ONE, ExitReason::StopLoss),
            trade_with(-Decimal::ONE, ExitReason::StopLoss),
            trade_with(Decimal::ONE, ExitReason::Signal),
            trade_with(Decimal::ONE, ExitReason::TrailingStop),
        ];
        let m = compute(
            Decimal::from(1000),
            &[point(0, 1000), point(1, 1010)],
            &trades,
        );

        assert_eq!(m.exits.time_stop, 3);
        assert_eq!(m.exits.take_profit, 1);
        assert_eq!(m.exits.stop_loss, 2);
        assert_eq!(m.exits.signal, 1);
        assert_eq!(m.exits.trailing_stop, 1);
        assert_eq!(
            m.exits.total(),
            m.num_trades,
            "every closed trade must be tallied exactly once"
        );
    }

    /// A run that closed nothing is all-zero — the same shape a pre-2026-09-09
    /// stored report deserializes to, which is why `total()` must be read
    /// beside `num_trades` rather than alone.
    #[test]
    fn no_trades_tallies_to_all_zero() {
        let m = compute(Decimal::from(1000), &[point(0, 1000)], &[]);
        assert_eq!(m.exits, ExitCounts::default());
        assert_eq!(m.exits.total(), 0);
        assert_eq!(m.num_trades, 0);
    }

    fn trade(pnl: Decimal) -> Trade {
        Trade {
            symbol: "AAPL.US".to_string(),
            entry_ts_ns: 0,
            entry_price: Decimal::ZERO,
            exit_ts_ns: 1,
            exit_price: Decimal::ZERO,
            qty: Decimal::ONE,
            pnl,
            reason: ExitReason::Signal,
        }
    }

    #[test]
    fn total_return_max_drawdown_and_trade_stats_are_hand_computable() {
        let curve = vec![
            point(0, 1000),
            point(1, 1200),
            point(2, 900),
            point(3, 1300),
            point(4, 1300),
        ];
        let trades = vec![
            trade(Decimal::from(10)),
            trade(Decimal::from(-5)),
            trade(Decimal::from(20)),
            trade(Decimal::from(-15)),
        ];

        let m = compute(Decimal::from(1000), &curve, &trades);

        assert_eq!(m.total_return_pct, Decimal::from(30)); // (1300-1000)/1000*100
        assert_eq!(m.max_drawdown_pct, Decimal::from(25)); // (1200-900)/1200*100
        assert_eq!(m.num_trades, 4);
        assert_eq!(m.win_rate_pct, Decimal::from(50)); // 2 of 4
        assert_eq!(m.avg_win, Decimal::from(15)); // (10+20)/2
        assert_eq!(m.avg_loss, Decimal::from(-10)); // (-5-15)/2
    }

    #[test]
    fn cagr_matches_the_hand_computed_square_root_within_tolerance() {
        // start=1000, end=1210, exactly 2 years span -> years=2, ratio=1.21,
        // growth = 1.21^0.5 = 1.1 -> cagr = 10%.
        let curve = vec![point(0, 1000), point(2 * NS_PER_YEAR, 1210)];
        let m = compute(Decimal::from(1000), &curve, &[]);
        let diff = (m.cagr_pct - Decimal::from(10)).abs();
        assert!(
            diff < Decimal::new(1, 3),
            "cagr_pct={} not within tolerance of 10",
            m.cagr_pct
        );
    }

    #[test]
    fn sharpe_matches_the_hand_computed_value_within_tolerance() {
        // Equally-year-spaced curve (annualization factor = 1 exactly):
        // returns [0.10, -0.10, 0.10, -0.02], mean=0.02, variance=0.0072,
        // stddev=sqrt(0.0072)~=0.0848528137, sharpe=mean/stddev~=0.2357022604.
        let curve = vec![
            point(0, 1000),
            point(NS_PER_YEAR, 1100),
            point(2 * NS_PER_YEAR, 990),
            point(3 * NS_PER_YEAR, 1089),
        ];
        // 1089 * 0.98 = 1067.22 -> use a Decimal literal since EquityPoint's
        // helper here takes an integer equity.
        let mut curve = curve;
        curve.push(EquityPoint {
            ts_ns: 4 * NS_PER_YEAR,
            equity: Decimal::new(106722, 2),
        });

        let m = compute(Decimal::from(1000), &curve, &[]);
        let diff = (m.sharpe - Decimal::new(235702, 6)).abs();
        assert!(
            diff < Decimal::new(1, 4),
            "sharpe={} not within tolerance",
            m.sharpe
        );
    }

    #[test]
    fn degenerate_inputs_return_zero_never_panic() {
        assert_eq!(
            compute(Decimal::ZERO, &[], &[]).total_return_pct,
            Decimal::ZERO
        );
        let flat = vec![point(0, 1000), point(1, 1000), point(2, 1000)];
        let m = compute(Decimal::from(1000), &flat, &[]);
        assert_eq!(m.sharpe, Decimal::ZERO); // zero stddev guarded
        assert_eq!(m.max_drawdown_pct, Decimal::ZERO);
    }
}
