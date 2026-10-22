//! Per-call cost metering (design doc Router step 5): `cost = (input_tokens
//! × in_price + output_tokens × out_price)`, plus prompt-cache writes and
//! reads at their own prices, as `Decimal` — money is never a
//! float (CLAUDE.md principle #4). `cost_micros` converts to an integer
//! micro-unit count ONLY at the final `metrics`-emission boundary
//! (Prometheus counters are integer-only); the actual cost arithmetic stays
//! `Decimal` end to end.

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::router::TierPrice;
use crate::types::Usage;

/// Cost of one call: tokens per thousand × the tier's price, cache writes
/// and reads each at their own price. Public so a caller's budget charges
/// exactly what the router meters.
pub fn compute_cost(usage: &Usage, price: &TierPrice) -> Decimal {
    let k = |tokens: u32| Decimal::from(tokens) / Decimal::from(1000);
    k(usage.input_tokens) * price.input_per_1k
        + k(usage.output_tokens) * price.output_per_1k
        + k(usage.cache_write_tokens) * price.cache_write_per_1k
        + k(usage.cache_read_tokens) * price.cache_read_per_1k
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
            ..Default::default()
        };
        let price = TierPrice::new(
            Decimal::from_str("3.00").unwrap(),
            Decimal::from_str("15.00").unwrap(),
        );
        // (2000/1000)*3.00 + (500/1000)*15.00 = 6.00 + 7.50 = 13.50
        assert_eq!(
            compute_cost(&usage, &price),
            Decimal::from_str("13.50").unwrap()
        );
    }

    /// Opus 5.5 at $4 / $20 per million, with Anthropic's cache prices:
    /// $5 to write, $0.20 to read.
    #[test]
    fn cache_writes_and_reads_are_each_charged_at_their_own_price() {
        let d = |s: &str| Decimal::from_str(s).unwrap();
        let price = TierPrice {
            cache_read_per_1k: d("0.0002"),
            ..TierPrice::new(d("0.004"), d("0.02"))
        };
        assert_eq!(price.cache_write_per_1k, d("0.005"), "1.25x the input");
        let usage = Usage {
            input_tokens: 300,
            output_tokens: 400,
            cache_write_tokens: 2_000,
            cache_read_tokens: 10_000,
        };
        // 0.3*0.004 + 0.4*0.02 + 2*0.005 + 10*0.0002 = 0.0012 + 0.008 + 0.01 + 0.002
        assert_eq!(compute_cost(&usage, &price), d("0.0212"));
        // Unset, the read price is 0.1x the input: metered high, never low.
        assert_eq!(
            TierPrice::new(d("0.004"), d("0.02")).cache_read_per_1k,
            d("0.0004")
        );
    }

    #[test]
    fn compute_cost_is_zero_when_price_is_zero() {
        let usage = Usage {
            input_tokens: 999_999,
            output_tokens: 999_999,
            ..Default::default()
        };
        let price = TierPrice::new(Decimal::ZERO, Decimal::ZERO);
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
