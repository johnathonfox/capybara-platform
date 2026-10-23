//! The setup vocabulary of `swing_v1`: six names, three families, each
//! family a long setup and its mirrored short. `IDEA_SWING_SETUPS` arms
//! them by name and its order breaks ties between setups.

use contracts::idea::Direction;
use serde::Serialize;

/// One named setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupName {
    TrendPullback,
    RallyToResistance,
    BaseBreak,
    BaseBreakdown,
    ClimaxReversal,
    ClimaxTop,
}

/// A long setup and its mirrored short. The per-setup quota
/// (`IDEA_SWING_MAX_PER_SETUP`) counts a family, so one family cannot fill
/// the day from either side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupFamily {
    TrendPullback,
    BaseBreak,
    ClimaxReversal,
}

impl SetupName {
    /// Every setup, in the default arming and tie order.
    pub const ALL: [SetupName; 6] = [
        SetupName::TrendPullback,
        SetupName::RallyToResistance,
        SetupName::BaseBreak,
        SetupName::BaseBreakdown,
        SetupName::ClimaxReversal,
        SetupName::ClimaxTop,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SetupName::TrendPullback => "trend_pullback",
            SetupName::RallyToResistance => "rally_to_resistance",
            SetupName::BaseBreak => "base_break",
            SetupName::BaseBreakdown => "base_breakdown",
            SetupName::ClimaxReversal => "climax_reversal",
            SetupName::ClimaxTop => "climax_top",
        }
    }

    /// The name as `IDEA_SWING_SETUPS` spells it; `None` for anything else.
    pub fn parse(s: &str) -> Option<SetupName> {
        SetupName::ALL.into_iter().find(|n| n.as_str() == s)
    }

    pub fn family(self) -> SetupFamily {
        match self {
            SetupName::TrendPullback | SetupName::RallyToResistance => SetupFamily::TrendPullback,
            SetupName::BaseBreak | SetupName::BaseBreakdown => SetupFamily::BaseBreak,
            SetupName::ClimaxReversal | SetupName::ClimaxTop => SetupFamily::ClimaxReversal,
        }
    }

    pub fn direction(self) -> Direction {
        match self {
            SetupName::TrendPullback | SetupName::BaseBreak | SetupName::ClimaxReversal => {
                Direction::Long
            }
            SetupName::RallyToResistance | SetupName::BaseBreakdown | SetupName::ClimaxTop => {
                Direction::Short
            }
        }
    }
}

impl SetupFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            SetupFamily::TrendPullback => "trend_pullback",
            SetupFamily::BaseBreak => "base_break",
            SetupFamily::ClimaxReversal => "climax_reversal",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_parses_back_and_serializes_as_spelled() {
        for n in SetupName::ALL {
            assert_eq!(SetupName::parse(n.as_str()), Some(n));
            assert_eq!(
                serde_json::to_value(n).unwrap(),
                serde_json::Value::String(n.as_str().to_string())
            );
        }
        assert_eq!(SetupName::parse("Trend_Pullback"), None);
        assert_eq!(SetupName::parse(""), None);
    }

    #[test]
    fn each_family_is_a_long_and_its_mirrored_short() {
        for family in [
            SetupFamily::TrendPullback,
            SetupFamily::BaseBreak,
            SetupFamily::ClimaxReversal,
        ] {
            let sides: Vec<Direction> = SetupName::ALL
                .into_iter()
                .filter(|n| n.family() == family)
                .map(SetupName::direction)
                .collect();
            assert_eq!(sides, [Direction::Long, Direction::Short], "{family:?}");
            assert_eq!(
                serde_json::to_value(family).unwrap(),
                serde_json::Value::String(family.as_str().to_string())
            );
        }
    }
}
