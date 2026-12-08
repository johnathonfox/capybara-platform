//! `GET /scanner/{window}` — serve the last published board of one window:
//! `premarket`, `regular` or `afterhours` (#227). Any other name is a `404`.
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
//! Outside a window's hours there is genuinely no scan for it, and that is a
//! `200` with a null body. An unreachable cache is a `503`, because we cannot tell
//! whether anything gapped. Collapsing the second into the first would render
//! an empty table under a working heading — the exact shape of the SP3 finding
//! where core-api returned an empty list *with* errors and the screen printed
//! it as a green "Clean sweep".

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use redis::AsyncCommands;
use serde::Serialize;
use serde_json::value::RawValue;

/// The key the `scanner` service publishes `window`'s board to
/// (`scanner::Window::key`, whose tests pin the same strings), or `None` for a
/// name that is not a window. A fixed list rather than a formatted key: the
/// path segment is caller input and must never choose a Redis key itself.
///
/// Kept out of the `lvc:*` namespace on purpose: those keys are read by the
/// risk engine's quote freshness gate, and a display feature must not share
/// keys with the order path.
pub fn window_key(window: &str) -> Option<&'static str> {
    match window {
        "premarket" => Some("scan:premarket:latest"),
        "regular" => Some("scan:regular:latest"),
        "afterhours" => Some("scan:afterhours:latest"),
        _ => None,
    }
}

/// The key the scanner publishes spec `spec`'s board for `window` under
/// (`scanner::publish::spec_key`), or `None` unless both are known: the
/// window one of three, the spec a compiled-in preset (#229). Caller input
/// never chooses a key by itself.
pub fn spec_key(window: &str, spec: &str) -> Option<String> {
    window_key(window)?;
    let preset = contracts::scan::preset(spec)?;
    preset
        .runs_in(window)
        .then(|| format!("scan:{window}:spec:{}", preset.name))
}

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
        .route("/scanner/specs", get(specs))
        .route("/scanner/{window}", get(scan))
        .route("/scanner/{window}/{spec}", get(spec_scan))
        .with_state(state)
}

/// The last published board of `window`, if one is current.
///
/// The document carries its own `window`, `generated_at_ns`, `feed` and
/// `full_tape`, so a caller can tell a fresh full-tape board from a stale or
/// IEX-built one without asking a second question.
pub async fn scan(State(st): State<ScannerState>, Path(window): Path<String>) -> Response {
    // Checked before the cache: an unknown window is the caller's mistake
    // whether or not Redis is up, and it must not read as an outage.
    let Some(key) = window_key(&window) else {
        return (
            StatusCode::NOT_FOUND,
            Json(ScanError {
                error: "unknown scanner window",
            }),
        )
            .into_response();
    };
    read_board(st, key).await
}

async fn read_board(st: ScannerState, key: &str) -> Response {
    let Some(mut conn) = st.redis else {
        return unavailable("scanner cache unavailable");
    };

    match conn.get::<_, Option<String>>(key).await {
        // Absent or expired: there is no current scan. A real, reportable
        // state — the scanner publishes each window only during its hours, so
        // this is the normal answer for most of the day.
        Ok(None) => Json(ScanResponse { scan: None }).into_response(),
        Ok(Some(raw)) => match RawValue::from_string(raw) {
            Ok(scan) => Json(ScanResponse { scan: Some(scan) }).into_response(),
            // Present but not JSON. Not "no scan" — something wrote garbage,
            // and saying so beats rendering an empty board.
            Err(e) => {
                tracing::error!(error = %e, key, "stored scan is not valid JSON");
                unavailable("stored scan is corrupt")
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, key, "scanner cache read failed");
            unavailable("scanner cache unreachable")
        }
    }
}

#[derive(Serialize)]
struct SpecSummary {
    name: String,
    title: String,
    description: String,
    windows: Vec<String>,
}

/// The compiled-in scan presets (#229), in their order.
pub async fn specs() -> Response {
    let list: Vec<SpecSummary> = contracts::scan::presets()
        .into_iter()
        .map(|s| SpecSummary {
            name: s.name,
            title: s.title,
            description: s.description,
            windows: s.windows,
        })
        .collect();
    Json(serde_json::json!({ "specs": list })).into_response()
}

/// The last published board of spec `spec` in `window`, if one is current:
/// the same answers as [`scan`] (200 with null when none, 503 when the cache
/// cannot be read), and 404 for a window or spec that is not known.
pub async fn spec_scan(
    State(st): State<ScannerState>,
    Path((window, spec)): Path<(String, String)>,
) -> Response {
    let Some(key) = spec_key(&window, &spec) else {
        return (
            StatusCode::NOT_FOUND,
            Json(ScanError {
                error: "unknown scanner window or spec",
            }),
        )
            .into_response();
    };
    read_board(st, &key).await
}

fn unavailable(error: &'static str) -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, Json(ScanError { error })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scanner service's `Window::key` pins the same three strings.
    #[test]
    fn each_window_reads_its_own_key_and_nothing_else_reads_any() {
        assert_eq!(window_key("premarket"), Some("scan:premarket:latest"));
        assert_eq!(window_key("regular"), Some("scan:regular:latest"));
        assert_eq!(window_key("afterhours"), Some("scan:afterhours:latest"));
        for other in [
            "",
            "latest",
            "PREMARKET",
            "premarket:latest",
            "*",
            "../premarket",
        ] {
            assert_eq!(window_key(other), None, "{other:?}");
        }
    }

    async fn status(window: &str) -> StatusCode {
        scan(
            State(ScannerState { redis: None }),
            Path(window.to_string()),
        )
        .await
        .status()
    }

    /// An unknown window is a 404 even with the cache down, and a known one
    /// with the cache down is the 503 "could not look", never an empty board.
    #[tokio::test]
    async fn an_unknown_window_is_not_found_and_a_known_one_reports_the_outage() {
        assert_eq!(status("overnight").await, StatusCode::NOT_FOUND);
        for w in ["premarket", "regular", "afterhours"] {
            assert_eq!(status(w).await, StatusCode::SERVICE_UNAVAILABLE, "{w}");
        }
    }

    /// A spec board's key exists only for a known window and a preset that
    /// runs in it; caller input never composes a key on its own.
    #[test]
    fn a_spec_key_needs_a_known_window_and_preset() {
        assert_eq!(
            spec_key("regular", "top-movers").as_deref(),
            Some("scan:regular:spec:top-movers")
        );
        assert_eq!(spec_key("overnight", "top-movers"), None);
        assert_eq!(spec_key("regular", "nope"), None);
        assert_eq!(spec_key("regular", "../latest"), None);
        assert_eq!(spec_key("regular", "TOP-MOVERS"), None);
    }

    #[tokio::test]
    async fn spec_routes_answer_404_503_and_the_list() {
        let st = || State(ScannerState { redis: None });
        let p = |w: &str, s: &str| Path((w.to_string(), s.to_string()));
        assert_eq!(
            spec_scan(st(), p("regular", "nope")).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            spec_scan(st(), p("regular", "top-movers")).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let list = specs().await;
        assert_eq!(list.status(), StatusCode::OK);
        let body = axum::body::to_bytes(list.into_body(), 1 << 20)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let names: Vec<&str> = v["specs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names[0], "top-movers");
        assert!(names.contains(&"halted"));
    }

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
