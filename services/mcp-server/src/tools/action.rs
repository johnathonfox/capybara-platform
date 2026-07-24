//! Action-tool parameter shapes. `submit_order` mirrors core-api's OrderRequest
//! (decimal-string money/qty) but this crate does NOT validate it — core-api's
//! risk gate is the sole authority. The order object is forwarded verbatim.
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct SubmitOrderParams {
    /// The full order object, forwarded verbatim to core-api POST /orders.
    pub order: serde_json::Value,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ClosePositionParams {
    pub instrument_id: String,
}

/// Registry instrument ids are `AAPL.US`/`BTC-USD.X` shaped — uppercase
/// letters, digits, `.` and `-` only; strategy ids are similarly shaped
/// alphanumeric-plus-punctuation tokens. Both `close_position`
/// (`/positions/{id}/close`), `get_strategy` (`/strategies/{id}`), and
/// `list_promotions` (`/strategies/{id}/promotions`) splice a caller-
/// controlled id into a core-api URL path built with `format!`. Requiring at
/// least one ASCII-alphanumeric character — on top of the non-empty and
/// charset checks — structurally rejects values made entirely of `.`/`-`
/// (e.g. `"."`, `".."`, `"..."`, `"-"`), which is what closes the
/// dot-segment-collapse class: a value like `".."` alone would otherwise
/// pass the charset check and, spliced into `/positions/../close`, get
/// collapsed by URL dot-segment normalization into `/close`. A real
/// registry id or strategy id always contains an alphanumeric character, so
/// this is not a functional restriction. This function's invariant is now
/// true for every value it accepts: no accepted value can be interpreted as
/// `.`/`..` path segments by the HTTP layer.
pub fn is_safe_path_segment(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && id.chars().any(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_registry_shaped_ids() {
        assert!(is_safe_path_segment("AAPL.US"));
        assert!(is_safe_path_segment("BTC-USD.X"));
    }

    #[test]
    fn rejects_path_metacharacters() {
        assert!(!is_safe_path_segment(""));
        assert!(!is_safe_path_segment("../admin"));
        assert!(!is_safe_path_segment("AAPL/US"));
        assert!(!is_safe_path_segment("AAPL US"));
        assert!(!is_safe_path_segment("AAPL?US"));
    }

    #[test]
    fn rejects_pure_dot_and_dash_ids() {
        assert!(!is_safe_path_segment("."));
        assert!(!is_safe_path_segment(".."));
        assert!(!is_safe_path_segment("..."));
        assert!(!is_safe_path_segment("-"));
    }
}
