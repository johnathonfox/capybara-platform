//! `GET /scanner/premarket` — serve the last published pre-market scan.
//!
//! Deliberately dumb. The `scanner` service owns every number on the board;
//! this hands the stored document through without recomputing or reshaping it,
//! so there is exactly one definition of a gap in the platform. The row schema
//! is therefore NOT mirrored here — the payload passes through as a
//! `RawValue`, which is what stops a second copy of it drifting from the
//! first.
//!
//! # "No scan" and "we do not know" are different answers
//!
//! Outside 04:00–09:30 ET there is genuinely no scan, and that is a `200` with
//! a null body. An unreachable cache is a `503`, because we cannot tell
//! whether anything gapped. Collapsing the second into the first would render
//! an empty table under a working heading — the exact shape of the SP3 finding
//! where core-api returned an empty list *with* errors and the screen printed
//! it as a green "Clean sweep".

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use redis::AsyncCommands;
use serde::Serialize;
use serde_json::value::RawValue;

/// The key the `scanner` service publishes to. Kept out of the `lvc:*`
/// namespace on purpose: those keys are read by the risk engine's quote
/// freshness gate, and a display feature must not share keys with the order
/// path.
pub const SCAN_KEY: &str = "scan:premarket:latest";

#[derive(Clone)]
pub struct ScannerState {
    /// `None` when Redis was never reachable at boot. Every request then
    /// answers `503` rather than an empty board.
    pub redis: Option<redis::aio::MultiplexedConnection>,
}

#[derive(Serialize)]
struct ScanResponse {
    /// The published document verbatim, or `null` when no scan is current.
    scan: Option<Box<RawValue>>,
}

#[derive(Serialize)]
struct ScanError {
    error: &'static str,
}

pub fn router(state: ScannerState) -> Router {
    Router::new()
        .route("/scanner/premarket", get(premarket))
        .with_state(state)
}

/// The last published scan, if one is current.
///
/// The document carries its own `generated_at_ns`, `feed` and `full_tape`, so
/// a caller can tell a fresh full-tape board from a stale or IEX-built one
/// without asking a second question.
pub async fn premarket(State(st): State<ScannerState>) -> Response {
    let Some(mut conn) = st.redis else {
        return unavailable("scanner cache unavailable");
    };

    match conn.get::<_, Option<String>>(SCAN_KEY).await {
        // Absent or expired: there is no current scan. A real, reportable
        // state — the scanner only publishes during the pre-market window, so
        // this is the normal answer for most of the day.
        Ok(None) => Json(ScanResponse { scan: None }).into_response(),
        Ok(Some(raw)) => match RawValue::from_string(raw) {
            Ok(scan) => Json(ScanResponse { scan: Some(scan) }).into_response(),
            // Present but not JSON. Not "no scan" — something wrote garbage,
            // and saying so beats rendering an empty board.
            Err(e) => {
                tracing::error!(error = %e, key = SCAN_KEY, "stored scan is not valid JSON");
                unavailable("stored scan is corrupt")
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, key = SCAN_KEY, "scanner cache read failed");
            unavailable("scanner cache unreachable")
        }
    }
}

fn unavailable(error: &'static str) -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, Json(ScanError { error })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The distinction the route exists to preserve. A caller must be able to
    /// tell "nothing is gapping" from "we could not look".
    #[test]
    fn an_absent_scan_serializes_as_an_explicit_null_not_an_empty_board() {
        let json = serde_json::to_string(&ScanResponse { scan: None }).unwrap();

        assert_eq!(json, r#"{"scan":null}"#);
        assert!(
            !json.contains("[]"),
            "an empty rows array would read as 'nothing gapped'"
        );
    }

    /// Pass-through, so the row schema has exactly one definition (in the
    /// scanner service) and cannot drift into a second one here.
    #[test]
    fn a_stored_document_passes_through_byte_for_byte() {
        let stored = r#"{"generated_at_ns":1755600000000000000,"feed":"sip","rows":[]}"#;

        let json = serde_json::to_string(&ScanResponse {
            scan: Some(RawValue::from_string(stored.to_string()).unwrap()),
        })
        .unwrap();

        assert_eq!(json, format!(r#"{{"scan":{stored}}}"#));
    }

    /// A nanosecond timestamp exceeds f64 integer precision. Passing the
    /// document through as raw text is what keeps it intact — decoding and
    /// re-encoding it through `serde_json::Value` would not.
    #[test]
    fn pass_through_preserves_nanosecond_precision() {
        let stored = r#"{"generated_at_ns":1755600000000000123}"#;

        let json = serde_json::to_string(&ScanResponse {
            scan: Some(RawValue::from_string(stored.to_string()).unwrap()),
        })
        .unwrap();

        assert!(json.contains("1755600000000000123"), "{json}");
    }
}
