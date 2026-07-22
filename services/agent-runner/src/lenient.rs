//! Lenient JSON parsing for INTERMEDIATE agent outputs (analyst findings,
//! debate turns) ONLY — ignores unknown keys via serde's default
//! deserialization behavior. Contrast: `contracts::spec::parse_any` is
//! STRICT (`#[serde(deny_unknown_fields)]` + JSON Schema) for the FINAL
//! strategy spec (ADR-15) — never call `parse_lenient` on that path.

use serde::de::DeserializeOwned;

/// Deserializes `json` into `T`, ignoring any JSON object keys `T` doesn't
/// declare a field for. For intermediate agent JSON only. Tolerates a
/// markdown/prose wrapper around the object (see `extract_json`).
pub fn parse_lenient<T: DeserializeOwned>(json: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(extract_json(json))
}

/// Intermediate agent replies sometimes arrive wrapped in markdown code
/// fences (```json ... ```) or with a short natural-language preamble/suffix,
/// even when the prompt forbids it (observed live: Anthropic haiku fences its
/// JSON regardless). For LENIENT intermediate parsing ONLY, return the
/// balanced JSON-object span — from the first `{` to its matching `}`,
/// honoring string literals and escapes — so any wrapper is discarded before
/// deserializing. If no balanced object is found, the input is returned
/// trimmed so serde still produces a meaningful error. The STRICT spec path
/// (`contracts::spec::parse_any`) never uses this.
pub(crate) fn extract_json(raw: &str) -> &str {
    let start = match raw.find('{') {
        Some(i) => i,
        None => return raw.trim(),
    };
    let mut depth = 0u32;
    let mut in_str = false;
    let mut escaped = false;
    for (offset, b) in raw[start..].bytes().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &raw[start..start + offset + 1];
                }
            }
            _ => {}
        }
    }
    raw.trim()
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

    #[test]
    fn parse_lenient_unwraps_a_markdown_json_fence() {
        // Exactly what Anthropic haiku returns live despite "no fences".
        let json = "```json\n{\"symbol\":\"BTC-USD.X\",\"confidence\":0.42}\n```";

        let finding: AnalystFinding = parse_lenient(json).unwrap();

        assert_eq!(finding.symbol, "BTC-USD.X");
        assert_eq!(finding.confidence, 0.42);
    }

    #[test]
    fn parse_lenient_strips_a_prose_preamble_and_suffix() {
        let json =
            "Here is the finding:\n{\"symbol\":\"AAPL\",\"confidence\":0.9}\nHope that helps!";

        let finding: AnalystFinding = parse_lenient(json).unwrap();

        assert_eq!(finding.symbol, "AAPL");
        assert_eq!(finding.confidence, 0.9);
    }

    #[test]
    fn extract_json_honors_braces_inside_string_literals() {
        // A '}' inside a string value must not close the object early.
        let raw = "prefix {\"symbol\":\"a}b{c\",\"confidence\":0.5} suffix";
        assert_eq!(
            extract_json(raw),
            "{\"symbol\":\"a}b{c\",\"confidence\":0.5}"
        );
    }

    #[test]
    fn extract_json_returns_the_full_span_for_nested_objects() {
        let raw = "```\n{\"a\":{\"b\":1},\"c\":2}\n```";
        assert_eq!(extract_json(raw), "{\"a\":{\"b\":1},\"c\":2}");
    }

    #[test]
    fn extract_json_returns_trimmed_input_when_no_object_present() {
        assert_eq!(extract_json("  no json here  "), "no json here");
    }
}
