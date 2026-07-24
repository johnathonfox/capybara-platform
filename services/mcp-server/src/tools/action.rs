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
/// letters, digits, `.` and `-` only. `close_position` splices this value
/// into a core-api URL path (`/positions/{id}/close`); reject anything
/// outside that charset here so a value like `../../admin` or an embedded
/// `/` can never be interpreted as extra path segments by the HTTP layer.
pub fn is_valid_instrument_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_registry_shaped_ids() {
        assert!(is_valid_instrument_id("AAPL.US"));
        assert!(is_valid_instrument_id("BTC-USD.X"));
    }

    #[test]
    fn rejects_path_metacharacters() {
        assert!(!is_valid_instrument_id(""));
        assert!(!is_valid_instrument_id("../admin"));
        assert!(!is_valid_instrument_id("AAPL/US"));
        assert!(!is_valid_instrument_id("AAPL US"));
        assert!(!is_valid_instrument_id("AAPL?US"));
    }
}
