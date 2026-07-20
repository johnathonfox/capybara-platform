//! The sidecar stated-metrics claim — an agent's (untrusted) assertion about
//! its own strategy, carried ALONGSIDE the spec, never inside it (the spec
//! schema stays additive-only/untouched). Every field optional: a candidate
//! may carry none, some, or all of them. Lenient by design (LESSONS: "the
//! spec stays strict; claims are lenient intermediate data") — no
//! `deny_unknown_fields`, so an agent-authored superset of fields still
//! deserializes.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct StatedMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_reward: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_return_pct: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_loss_pct: Option<Decimal>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_with_every_field_absent() {
        let claims: StatedMetrics = serde_json::from_str("{}").unwrap();
        assert_eq!(claims, StatedMetrics::default());
    }

    #[test]
    fn deserializes_a_partial_claim() {
        let claims: StatedMetrics = serde_json::from_str(r#"{"risk_reward": "2.5"}"#).unwrap();
        assert_eq!(claims.risk_reward, Some(Decimal::new(25, 1)));
        assert_eq!(claims.expected_return_pct, None);
    }

    #[test]
    fn tolerates_an_unknown_field_lenient_intermediate_data() {
        let claims: StatedMetrics =
            serde_json::from_str(r#"{"risk_reward": "2.5", "confidence": "high"}"#).unwrap();
        assert_eq!(claims.risk_reward, Some(Decimal::new(25, 1)));
    }
}
