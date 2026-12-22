//! Portfolio-level kill switches (checked every bar, regardless of
//! position) and the entry gate (`max_positions` / `max_gross_exposure`).

use rust_decimal::Decimal;

use crate::{checked_pct_level, HaltReason, Position};

/// Validated, `Decimal`-converted risk config, built once by
/// `Interpreter::new()`.
#[derive(Debug, Clone, Copy)]
pub struct RiskParams {
    pub max_positions: u32,
    pub max_gross_exposure: Decimal,
    pub daily_loss_kill_pct: Decimal,
    pub max_drawdown_kill_pct: Decimal,
}

/// Daily-loss kill checked before drawdown kill (arbitrary but fixed
/// order — a bar that trips both reports the daily-loss reason).
pub fn check_kill_switches(
    params: &RiskParams,
    equity: Decimal,
    day_start_equity: Decimal,
    peak_equity: Decimal,
) -> Option<HaltReason> {
    if let Some(floor) = checked_pct_level(day_start_equity, params.daily_loss_kill_pct, false) {
        if equity <= floor {
            return Some(HaltReason::DailyLossKill);
        }
    }
    if let Some(floor) = checked_pct_level(peak_equity, params.max_drawdown_kill_pct, false) {
        if equity <= floor {
            return Some(HaltReason::MaxDrawdownKill);
        }
    }
    None
}

/// Sum of each open position's current value as a fraction of equity
/// (`|qty| * avg_price / equity`). Uses `abs(qty)` because gross exposure is
/// magnitude-based: shorts contribute positive exposure just like longs
/// (relevant once `Side::Short` exists). `equity <= 0` (can't express a
/// fraction of nothing/negative equity) or any overflow fails closed to
/// `Decimal::MAX` — "exposure is unknowable, treat it as maxed out" — never a panic.
pub fn existing_gross_exposure(positions: &[Position], equity: Decimal) -> Decimal {
    if equity <= Decimal::ZERO {
        return Decimal::MAX;
    }
    let mut total = Decimal::ZERO;
    for p in positions {
        let Some(value) = p.qty.abs().checked_mul(p.avg_price) else {
            return Decimal::MAX;
        };
        let Some(fraction) = value.checked_div(equity) else {
            return Decimal::MAX;
        };
        total = match total.checked_add(fraction) {
            Some(t) => t,
            None => return Decimal::MAX,
        };
    }
    total
}

/// The spec's own limit that stops another entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryLimit {
    MaxPositions,
    MaxGrossExposure,
}

/// Entry gate: another position may open only if under `max_positions` AND
/// `existing_gross_exposure + new_target_fraction <= max_gross_exposure`.
/// `None` when it may; otherwise the limit that stops it. Overflow on the
/// addition fails closed, never panics.
pub fn entry_limit(
    params: &RiskParams,
    open_position_count: u32,
    existing_gross_exposure: Decimal,
    new_target_fraction: Decimal,
) -> Option<EntryLimit> {
    if open_position_count >= params.max_positions {
        return Some(EntryLimit::MaxPositions);
    }
    match existing_gross_exposure.checked_add(new_target_fraction) {
        Some(total) if total <= params.max_gross_exposure => None,
        _ => Some(EntryLimit::MaxGrossExposure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> RiskParams {
        RiskParams {
            max_positions: 5,
            max_gross_exposure: Decimal::new(5, 1), // 0.5
            daily_loss_kill_pct: Decimal::from(2),
            max_drawdown_kill_pct: Decimal::from(8),
        }
    }

    #[test]
    fn daily_loss_kill_triggers_at_the_exact_boundary() {
        // floor = 100_000 * 0.98 = 98_000
        let halt = check_kill_switches(
            &params(),
            Decimal::from(98_000),
            Decimal::from(100_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, Some(HaltReason::DailyLossKill));
    }

    #[test]
    fn drawdown_kill_triggers_independently_of_daily_loss() {
        // day_start=90_000 (no daily-loss trigger: floor=88_200, equity=92_000
        // is above it). peak=100_000, floor=92_000, equity=92_000 -> triggers.
        let halt = check_kill_switches(
            &params(),
            Decimal::from(92_000),
            Decimal::from(90_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, Some(HaltReason::MaxDrawdownKill));
    }

    #[test]
    fn no_kill_when_equity_is_healthy() {
        let halt = check_kill_switches(
            &params(),
            Decimal::from(100_000),
            Decimal::from(100_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, None);
    }

    #[test]
    fn max_positions_blocks_regardless_of_exposure() {
        let mut p = params();
        p.max_positions = 2;
        assert_eq!(
            entry_limit(&p, 2, Decimal::ZERO, Decimal::new(1, 2)),
            Some(EntryLimit::MaxPositions)
        );
    }

    #[test]
    fn gross_exposure_gate_allows_under_the_cap_and_blocks_over_it() {
        let p = params(); // max_gross_exposure = 0.5
        assert_eq!(
            entry_limit(&p, 0, Decimal::new(4, 1), Decimal::new(5, 2)),
            None
        ); // 0.4+0.05<=0.5
        assert_eq!(
            entry_limit(&p, 0, Decimal::new(4, 1), Decimal::new(2, 1)),
            Some(EntryLimit::MaxGrossExposure)
        ); // 0.4+0.2>0.5
    }

    #[test]
    fn existing_gross_exposure_sums_position_value_over_equity() {
        let positions = vec![
            Position {
                symbol: "AAPL.US".into(),
                qty: Decimal::from(10),
                avg_price: Decimal::from(100),
            },
            Position {
                symbol: "MSFT.US".into(),
                qty: Decimal::from(5),
                avg_price: Decimal::from(200),
            },
        ];
        // (10*100 + 5*200) / 10_000 = 2_000 / 10_000 = 0.2
        assert_eq!(
            existing_gross_exposure(&positions, Decimal::from(10_000)),
            Decimal::new(2, 1)
        );
    }

    #[test]
    fn existing_gross_exposure_fails_closed_on_non_positive_equity() {
        let positions = vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::from(10),
            avg_price: Decimal::from(100),
        }];
        assert_eq!(
            existing_gross_exposure(&positions, Decimal::ZERO),
            Decimal::MAX
        );
        assert_eq!(
            existing_gross_exposure(&positions, Decimal::from(-1)),
            Decimal::MAX
        );
    }

    #[test]
    fn gross_exposure_counts_short_magnitude() {
        // A short position (negative qty) should contribute the same positive
        // exposure magnitude as an equivalent long position (positive qty).
        let long_positions = vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::from(10),
            avg_price: Decimal::from(100),
        }];
        let short_positions = vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::from(-10),
            avg_price: Decimal::from(100),
        }];
        let equity = Decimal::from(10_000);

        // Both should produce (|10| * 100) / 10_000 = 0.1
        let long_exposure = existing_gross_exposure(&long_positions, equity);
        let short_exposure = existing_gross_exposure(&short_positions, equity);
        assert_eq!(long_exposure, short_exposure);
        assert_eq!(long_exposure, Decimal::new(1, 1)); // 0.1
    }
}
