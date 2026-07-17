//! `target_fraction`: the fraction of equity (0..=1) a fresh entry should
//! be sized at, per the spec's `Sizing` method. `SizingParams::from_spec`
//! is the `f64`→`Decimal` conversion boundary — `target_fraction` never
//! touches `f64`.

use contracts::spec::Sizing;
use rust_decimal::Decimal;

use crate::{f64_to_decimal, EngineError};

/// Validated, `Decimal`-converted sizing config, built once by
/// `Interpreter::new()`.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum SizingParams {
    FixedFraction {
        position_pct: Decimal,
    },
    VolTarget {
        annual_vol_target_pct: Decimal,
        max_position_pct: Decimal,
    },
}

#[allow(dead_code)]
impl SizingParams {
    pub fn from_spec(sizing: &Sizing) -> Result<Self, EngineError> {
        match sizing {
            Sizing::FixedFraction { position_pct } => Ok(Self::FixedFraction {
                position_pct: f64_to_decimal("sizing.position_pct", *position_pct)?,
            }),
            Sizing::VolTarget {
                annual_vol_target_pct,
                max_position_pct,
            } => Ok(Self::VolTarget {
                annual_vol_target_pct: f64_to_decimal(
                    "sizing.annual_vol_target_pct",
                    *annual_vol_target_pct,
                )?,
                max_position_pct: f64_to_decimal("sizing.max_position_pct", *max_position_pct)?,
            }),
        }
    }
}

/// `FixedFraction`: `position_pct / 100`, always available.
///
/// `VolTarget`: `min(annual_vol_target_pct / realized_vol, max_position_pct /
/// 100)`. `crate::indicators::RealizedVol` reports volatility as a
/// *percentage* (e.g. `30` means 30% annualized vol), and
/// `annual_vol_target_pct` is likewise a percentage — so
/// `annual_vol_target_pct / realized_vol` is a ratio of two percentages,
/// i.e. an already-dimensionless leverage fraction, and must NOT be divided
/// by 100 again. The `max_position_pct` cap, by contrast, is expressed as a
/// percentage and must be divided by 100 to become a fraction before the
/// `min`. `None` while `realized_vol_pct` is `None` (warmup) or
/// non-positive, and on arithmetic overflow.
#[allow(dead_code)]
pub fn target_fraction(
    params: &SizingParams,
    realized_vol_pct: Option<Decimal>,
) -> Option<Decimal> {
    let hundred = Decimal::from(100);
    match params {
        SizingParams::FixedFraction { position_pct } => position_pct.checked_div(hundred),
        SizingParams::VolTarget {
            annual_vol_target_pct,
            max_position_pct,
        } => {
            let vol = realized_vol_pct?;
            if vol <= Decimal::ZERO {
                return None;
            }
            let raw = annual_vol_target_pct.checked_div(vol)?;
            let cap = max_position_pct.checked_div(hundred)?;
            Some(raw.min(cap))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_fraction_divides_by_100() {
        let params = SizingParams::FixedFraction {
            position_pct: Decimal::from(25),
        };
        assert_eq!(target_fraction(&params, None), Some(Decimal::new(25, 2)));
    }

    #[test]
    fn vol_target_is_none_during_warmup() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(target_fraction(&params, None), None);
    }

    #[test]
    fn vol_target_is_none_when_vol_is_non_positive() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(target_fraction(&params, Some(Decimal::ZERO)), None);
        assert_eq!(target_fraction(&params, Some(Decimal::from(-5))), None);
    }

    /// annual_vol_target_pct=20, realized_vol=40, max_position_pct=50 ->
    /// raw = 20/40 = 0.5, cap = 50/100 = 0.50, min(0.5, 0.5) = 0.5.
    #[test]
    fn vol_target_below_cap_uses_the_raw_ratio() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(
            target_fraction(&params, Some(Decimal::from(40))),
            Some(Decimal::new(5, 1))
        );
    }

    /// annual_vol_target_pct=60, realized_vol=40, max_position_pct=50 ->
    /// raw = 60/40 = 1.5, cap = 50/100 = 0.50, min(1.5, 0.5) = 0.5 (capped).
    #[test]
    fn vol_target_caps_at_max_position_pct() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(60),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(
            target_fraction(&params, Some(Decimal::from(40))),
            Some(Decimal::new(5, 1))
        );
    }
}
