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
