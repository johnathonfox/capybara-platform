//! core-api's own run of the trade-idea gate. Whatever the runner reports,
//! the verdict stored is this one, computed against the context snapshot
//! core-api itself stored.
use contracts::idea::{Direction, TradeIdea};
use rust_decimal::Decimal;
use trade_idea::{check_idea, GateContext, IdeaGateConfig, IdeaGateReport};

/// The facts from the latest stored context snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextFacts {
    pub reference_px: Option<Decimal>,
    pub shortable: Option<bool>,
    pub atr14: Option<Decimal>,
    pub earnings_in_days: Option<i32>,
    pub earnings_reported_days_ago: Option<i32>,
}

#[derive(Debug)]
pub enum GateOutcome {
    /// Parsed and judged. The verdict may still be Fail.
    Judged(Box<TradeIdea>, IdeaGateReport),
    /// Not a valid v0.1 trade idea at all.
    Malformed(Vec<String>),
}

pub fn judge(
    idea_json: &serde_json::Value,
    symbol: &str,
    direction_hint: Option<Direction>,
    facts: &ContextFacts,
    cfg: &IdeaGateConfig,
) -> GateOutcome {
    if let Err(errors) = contracts::idea::validate_json(idea_json) {
        return GateOutcome::Malformed(errors);
    }
    let idea: TradeIdea = match serde_json::from_value(idea_json.clone()) {
        Ok(i) => i,
        Err(e) => return GateOutcome::Malformed(vec![e.to_string()]),
    };
    let ctx = GateContext {
        expected_symbol: symbol.to_string(),
        reference_px: facts.reference_px,
        direction_hint,
        shortable: facts.shortable,
        atr14: facts.atr14,
        // A negative day count is nonsense; treat it as unknown.
        earnings_in_days: facts.earnings_in_days.and_then(|d| u32::try_from(d).ok()),
        earnings_reported_days_ago: facts
            .earnings_reported_days_ago
            .and_then(|d| u32::try_from(d).ok()),
    };
    let report = check_idea(&idea, &ctx, cfg);
    GateOutcome::Judged(Box::new(idea), report)
}

pub fn direction_str(d: Direction) -> &'static str {
    match d {
        Direction::Long => "long",
        Direction::Short => "short",
    }
}

pub fn parse_direction(s: &str) -> Option<Direction> {
    match s {
        "long" => Some(Direction::Long),
        "short" => Some(Direction::Short),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use trade_idea::Verdict;

    fn example() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../contracts/schemas/examples/trade_idea/long-breakout.json"
        ))
        .unwrap()
    }

    fn facts() -> ContextFacts {
        ContextFacts {
            reference_px: Some(Decimal::from_str("181.90").unwrap()),
            shortable: Some(true),
            atr14: Some(Decimal::from(5)),
            earnings_in_days: Some(30),
            earnings_reported_days_ago: None,
        }
    }

    #[test]
    fn a_good_idea_passes() {
        match judge(
            &example(),
            "NVDA",
            None,
            &facts(),
            &IdeaGateConfig::default(),
        ) {
            GateOutcome::Judged(_, r) => assert_eq!(r.verdict, Verdict::Pass, "{:?}", r.violations),
            GateOutcome::Malformed(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn our_stored_reference_price_decides_the_band_not_the_runner() {
        let mut f = facts();
        f.reference_px = Some(Decimal::from(150));
        match judge(&example(), "NVDA", None, &f, &IdeaGateConfig::default()) {
            GateOutcome::Judged(_, r) => assert_eq!(r.verdict, Verdict::Fail),
            GateOutcome::Malformed(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn unknown_fields_are_malformed() {
        let mut v = example();
        v["auto_submit"] = true.into();
        assert!(matches!(
            judge(&v, "NVDA", None, &facts(), &IdeaGateConfig::default()),
            GateOutcome::Malformed(_)
        ));
    }

    #[test]
    fn negative_earnings_days_count_as_unknown() {
        let mut f = facts();
        f.earnings_in_days = Some(-1);
        match judge(&example(), "NVDA", None, &f, &IdeaGateConfig::default()) {
            GateOutcome::Judged(_, r) => {
                assert!(r.flags.contains(&trade_idea::Flag::EarningsUnknown))
            }
            GateOutcome::Malformed(e) => panic!("{e:?}"),
        }
    }
}
