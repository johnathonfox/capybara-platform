//! Lenient JSON parsing for INTERMEDIATE agent outputs (analyst findings,
//! debate turns) ONLY — ignores unknown keys via serde's default
//! deserialization behavior. Contrast: `contracts::spec::parse_any` is
//! STRICT (`#[serde(deny_unknown_fields)]` + JSON Schema) for the FINAL
//! strategy spec (ADR-15) — never call `parse_lenient` on that path.

use serde::de::DeserializeOwned;

/// Deserializes `json` into `T`, ignoring any JSON object keys `T` doesn't
/// declare a field for. For intermediate agent JSON only.
pub fn parse_lenient<T: DeserializeOwned>(json: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct AnalystFinding {
        symbol: String,
        confidence: f64,
    }

    #[test]
    fn parse_lenient_ignores_unknown_keys() {
        let json =
            r#"{"symbol":"AAPL","confidence":0.8,"future_field_slice_p_hasnt_seen_yet":"x"}"#;

        let finding: AnalystFinding = parse_lenient(json).unwrap();

        assert_eq!(
            finding,
            AnalystFinding {
                symbol: "AAPL".to_string(),
                confidence: 0.8,
            }
        );
    }

    #[test]
    fn parse_lenient_parses_a_valid_exact_match() {
        let json = r#"{"symbol":"BTC-USD.X","confidence":0.42}"#;

        let finding: AnalystFinding = parse_lenient(json).unwrap();

        assert_eq!(finding.symbol, "BTC-USD.X");
        assert_eq!(finding.confidence, 0.42);
    }

    #[test]
    fn parse_lenient_still_errors_on_a_missing_required_field() {
        let json = r#"{"symbol":"AAPL"}"#;

        let result: Result<AnalystFinding, _> = parse_lenient(json);

        assert!(result.is_err(), "a missing required field must still fail");
    }

    #[test]
    fn parse_lenient_still_errors_on_malformed_json() {
        let json = "{not valid json";

        let result: Result<AnalystFinding, _> = parse_lenient(json);

        assert!(result.is_err());
    }
}
