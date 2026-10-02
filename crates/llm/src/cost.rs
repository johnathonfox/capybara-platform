//! Per-call cost metering (design doc Router step 5): `cost = (input_tokens
//! × in_price + output_tokens × out_price)` as `Decimal` — money is never a
//! float (CLAUDE.md principle #4). `cost_micros` converts to an integer
//! micro-unit count ONLY at the final `metrics`-emission boundary
//! (Prometheus counters are integer-only); the actual cost arithmetic stays
//! `Decimal` end to end.

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::router::TierPrice;
use crate::types::Usage;

/// Cost of one call: tokens per thousand × the tier's price. Public so a
/// caller's budget charges exactly what the router meters.
pub fn compute_cost(usage: &Usage, price: &TierPrice) -> Decimal {
    let input_thousands = Decimal::from(usage.input_tokens) / Decimal::from(1000);
    let output_thousands = Decimal::from(usage.output_tokens) / Decimal::from(1000);
    input_thousands * price.input_per_1k + output_thousands * price.output_per_1k
}

pub(crate) fn cost_micros(cost: Decimal) -> u64 {
    (cost * Decimal::from(1_000_000u64))
        .round()
        .to_u64()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn compute_cost_multiplies_tokens_per_thousand_by_price() {
        let usage = Usage {
            input_tokens: 2_000,
            output_tokens: 500,
        };
        let price = TierPrice {
            input_per_1k: Decimal::from_str("3.00").unwrap(),
            output_per_1k: Decimal::from_str("15.00").unwrap(),
        };
        // (2000/1000)*3.00 + (500/1000)*15.00 = 6.00 + 7.50 = 13.50
        assert_eq!(
            compute_cost(&usage, &price),
            Decimal::from_str("13.50").unwrap()
        );
    }

    #[test]
    fn compute_cost_is_zero_when_price_is_zero() {
        let usage = Usage {
            input_tokens: 999_999,
            output_tokens: 999_999,
        };
        let price = TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        };
        assert_eq!(compute_cost(&usage, &price), Decimal::ZERO);
    }

    #[test]
    fn cost_micros_scales_decimal_cost_to_integer_micro_units() {
        let cost = Decimal::from_str("0.0034").unwrap();
        assert_eq!(cost_micros(cost), 3_400);
    }

    #[test]
    fn cost_micros_rounds_rather_than_truncates() {
        // 0.0000015 * 1_000_000 = 1.5 -> rounds to 2, not 1.
        let cost = Decimal::from_str("0.0000015").unwrap();
        assert_eq!(cost_micros(cost), 2);
    }
}
