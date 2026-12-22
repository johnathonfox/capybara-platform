//! "Ask the analyst" for a bracket's levels (DECISIONS 24): the operator's
//! request, the facts core-api hands the analyst, what the analyst proposes,
//! and core-api's own check of it.
//!
//! The analyst only proposes: the ticket shows the proposal beside core-api's
//! recomputation, and the operator's own click fills the take-profit and
//! stop-loss fields and their own submit sends the order (CLAUDE.md
//! principle 1, DECISIONS 21). Hand-written and the only definition, so a
//! change here is a change to the wire: additive only, like `brief_ops`.

use crate::run_fingerprint::RunFingerprint;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// An ask's lifecycle.
pub mod status {
    /// Waiting for the analyst worker to claim it.
    pub const QUEUED: &str = "queued";
    /// Claimed: the analyst is answering.
    pub const CLAIMED: &str = "claimed";
    /// Answered; core-api has checked the proposal (`check` says whether it
    /// can be used).
    pub const DONE: &str = "done";
    /// The analyst could not answer, or its claim lapsed.
    pub const FAILED: &str = "failed";
    /// Nobody claimed it in time.
    pub const EXPIRED: &str = "expired";

    /// Whether nothing more will happen to an ask in `s`.
    pub fn is_final(s: &str) -> bool {
        matches!(s, DONE | FAILED | EXPIRED)
    }
}

/// The longest rationale core-api keeps; a longer one is cut at a character
/// boundary, never refused (the levels are the answer, the prose explains).
pub const RATIONALE_MAX_CHARS: usize = 800;

/// The operator's ask: the ticket's side and entry, and whether that entry
/// is a market order's touch rather than a price on the ticket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAnalystAsk {
    pub side: String,
    pub entry: Decimal,
    #[serde(default)]
    pub from_quote: bool,
}

/// One completed daily bar, oldest first in [`AnalystContext::bars`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalystBar {
    /// The session's Eastern date, YYYY-MM-DD.
    pub date: String,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
}

/// What core-api hands the analyst: its own facts, from the same
/// split-adjusted daily bars the rule-based suggestion is measured from.
/// Nothing here comes from a model or from free text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalystContext {
    pub instrument_id: String,
    pub symbol: String,
    /// `buy` or `sell`.
    pub side: String,
    pub entry: Decimal,
    pub from_quote: bool,
    /// ATR(14), Wilder, over the completed bars.
    pub atr14: Decimal,
    /// The newest completed daily bars, oldest first.
    pub bars: Vec<AnalystBar>,
    /// The rule-based suggestion for the same ask (`trade_idea::levels::suggest`).
    pub rule_stop: Decimal,
    pub rule_target: Decimal,
    /// The instrument's overnight-gap tails, when the gate trusts them:
    /// signed percentages of the 1% and 99% quantiles.
    #[serde(default)]
    pub gap_p1_pct: Option<Decimal>,
    #[serde(default)]
    pub gap_p99_pct: Option<Decimal>,
    #[serde(default)]
    pub gap_samples: Option<i32>,
}

/// What the analyst proposes. Its stated reward/risk is recorded and compared,
/// never used (CLAUDE.md: never trust model-stated numbers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalystProposal {
    pub stop: Decimal,
    pub target: Decimal,
    #[serde(default)]
    pub stated_risk_reward: Option<Decimal>,
    pub rationale: String,
}

/// core-api's check of a proposal, recomputed from its prices and the ask's
/// own entry and ATR. `ok` is whether the ticket offers to use it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnalystCheck {
    pub ok: bool,
    /// Why it cannot be used, in words, every one found.
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub risk_per_unit: Option<Decimal>,
    #[serde(default)]
    pub reward_per_unit: Option<Decimal>,
    /// reward / risk, 2 places, rounded toward zero.
    #[serde(default)]
    pub risk_reward: Option<Decimal>,
    /// The stop's distance from the entry in ATRs, 2 places.
    #[serde(default)]
    pub stop_atr: Option<Decimal>,
    /// The analyst stated a reward/risk the prices do not give.
    #[serde(default)]
    pub stated_differs: bool,
}

/// An ask as the ticket reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalystAskView {
    pub id: String,
    pub status: String,
    pub instrument_id: String,
    pub side: String,
    pub entry: Decimal,
    pub from_quote: bool,
    pub created_at_ns: i64,
    #[serde(default)]
    pub proposal: Option<AnalystProposal>,
    /// The model that answered.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub check: Option<AnalystCheck>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub cost_usd: Option<Decimal>,
}

/// What the worker reports for a claimed ask.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalystRun {
    pub cost_usd: Decimal,
    #[serde(default)]
    pub tokens_in: Option<i64>,
    #[serde(default)]
    pub tokens_out: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// `rationale` cut to [`RATIONALE_MAX_CHARS`] characters, at a character
/// boundary, trimmed.
pub fn clip_rationale(rationale: &str) -> String {
    rationale
        .trim()
        .chars()
        .take(RATIONALE_MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// Prices travel as decimal strings (the worker turns a model's JSON
    /// numbers into their own text before this decode); unknown keys and a
    /// missing price are refused.
    #[test]
    fn a_proposal_is_strict_and_its_prices_are_decimal_strings() {
        let p: AnalystProposal = serde_json::from_str(
            r#"{"stop":"334.07","target":"346.46","stated_risk_reward":"2","rationale":"x"}"#,
        )
        .unwrap();
        assert_eq!(p.stop, Decimal::from_str("334.07").unwrap());
        assert_eq!(p.target, Decimal::from_str("346.46").unwrap());
        assert!(serde_json::from_str::<AnalystProposal>(
            r#"{"stop":"1","target":"2","rationale":"x","entry":"9"}"#
        )
        .is_err());
        assert!(
            serde_json::from_str::<AnalystProposal>(r#"{"stop":"1","rationale":"x"}"#).is_err()
        );
    }

    #[test]
    fn statuses_say_which_are_final() {
        for s in [status::DONE, status::FAILED, status::EXPIRED] {
            assert!(status::is_final(s));
        }
        for s in [status::QUEUED, status::CLAIMED, "other"] {
            assert!(!status::is_final(s));
        }
    }

    #[test]
    fn a_long_rationale_is_cut_at_a_character() {
        let long = "é".repeat(RATIONALE_MAX_CHARS + 5);
        assert_eq!(clip_rationale(&long).chars().count(), RATIONALE_MAX_CHARS);
        assert_eq!(clip_rationale("  a b  "), "a b");
    }
}
