//! Publishing the scan: one Redis document per window, with a TTL.
//!
//! # Why one key per window
//!
//! The pre-market, regular and after-hours boards are different measurements
//! (#227): the after-hours board ranks the move since TODAY's close, the
//! other two the gap from yesterday's. One key per window
//! ([`crate::Window::key`]) means a reader asks for a window by name and can
//! never be handed another window's numbers under its heading.
//!
//! # Why one key and not one per symbol
//!
//! `lvc:quote:*` is read by the risk engine's freshness gate
//! (`core-api/src/submit/quote_cache.rs`), so the scanner stays out of that
//! namespace entirely — a display feature must not share keys with the order
//! path. A single document is also atomic: a reader never catches a
//! half-written board, and there is no enumeration index to maintain (the LVC
//! needed `lvc:positions` for exactly that reason).
//!
//! # Why a TTL
//!
//! So a dead scanner reads as absent rather than as a quiet market. Without
//! one, yesterday's gappers would sit in Redis looking live — the failure this
//! platform keeps rediscovering, where a stale number is indistinguishable
//! from a current one.

use std::time::Duration;

use redis::AsyncCommands;
use serde::Serialize;

use chrono::NaiveDate;

use crate::rank::ScanRow;
use crate::Window;

/// Which vendor's snapshot the board's moves were read from (#228).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FactsSource {
    /// Alpaca's batched snapshots, the default.
    Alpaca,
    /// Massive's all-tickers snapshot, where armed and found real time
    /// (`crate::massive`), with Alpaca for any symbol Massive did not name.
    Massive,
}

impl FactsSource {
    pub fn as_str(self) -> &'static str {
        match self {
            FactsSource::Alpaca => "alpaca",
            FactsSource::Massive => "massive",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanDocument {
    /// Which board this is. Also the key it is stored under, so a document
    /// can be checked against the key it was read from.
    pub window: Window,
    pub generated_at_ns: i64,
    /// The vendor feed this board was built from, carried so the UI can say
    /// so. On `iex` a pre-market scan sees ~0.65% of real volume.
    pub feed: String,
    pub full_tape: bool,
    /// Whose snapshot the moves came from this pass. `feed` and `full_tape`
    /// describe Alpaca's data either way: they also cover the window volume
    /// and any symbol Massive did not name.
    pub facts_source: FactsSource,
    /// Symbols the vendor answered for.
    pub scanned: usize,
    /// Rows on the board after ranking and truncation.
    pub ranked: usize,
    /// Symbols that could not be honestly ranked — no last trade, no
    /// reference close, or (after hours) no close today. Published so
    /// "nothing moved" and "we could not tell" stay distinguishable.
    pub unrankable: usize,
    /// Warrants, units and rights (and symbols outside the order path's
    /// grammar) left out of the universe before the scan (#225). Published so
    /// a board without them reads as a choice, not as missing data.
    pub dropped_non_equity: usize,
    /// The session the rows' `adv20` was computed to (the universe facts'
    /// `as_of`, #226), or `None` when no facts were read: the hash expired,
    /// was never written, or could not be read. The oldest if they differ,
    /// which they do not: the job replaces the whole hash at once.
    pub facts_as_of: Option<NaiveDate>,
    /// When this pass read the halts feed (#233), or `None` when it is off
    /// (`SCANNER_HALTS_URL` unset) or the read failed: no halt on a row then
    /// means "not checked", not "not halted".
    pub halts_read_at_ns: Option<i64>,
    /// Symbols the feed showed halted at that read, board or not.
    pub halted_now: Option<usize>,
    /// Which spec cut this board (#229), or `None` for the window's default
    /// board (the top rows by size of move).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<SpecInfo>,
    pub rows: Vec<ScanRow>,
}

/// A spec board's own counts, so "nothing matched" and "we could not tell"
/// stay apart.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpecInfo {
    pub name: String,
    pub title: String,
    pub description: String,
    /// Rows that matched before the spec's limit.
    pub matched: usize,
    /// Rows a predicate could not judge (a value unknown): not matched, not
    /// rejected.
    pub unmeasured: usize,
    /// How many symbols' window volume was read this pass. A volume
    /// predicate counts the others unmeasured.
    pub volume_read_for: usize,
}

/// The Redis key a spec's board for `window` is published under. core-api's
/// `scanner::spec_key` builds the same string from a preset it knows; each
/// side's tests pin the shape.
pub fn spec_key(window: Window, spec: &str) -> String {
    format!("scan:{}:spec:{spec}", window.as_str())
}

/// The key and the value a board is stored as: its own window's key, so the
/// key and the document's `window` cannot disagree.
pub fn encode(doc: &ScanDocument) -> serde_json::Result<(String, String)> {
    let key = match &doc.spec {
        Some(s) => spec_key(doc.window, &s.name),
        None => doc.window.key().to_string(),
    };
    Ok((key, serde_json::to_string(doc)?))
}

pub async fn publish(
    conn: &mut redis::aio::MultiplexedConnection,
    doc: &ScanDocument,
    ttl: Duration,
) -> anyhow::Result<()> {
    let (key, json) = encode(doc)?;
    conn.set_ex::<_, _, ()>(key, json, ttl.as_secs()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> ScanDocument {
        ScanDocument {
            window: Window::AfterHours,
            generated_at_ns: 1_755_600_000_000_000_000,
            feed: "sip".to_string(),
            full_tape: true,
            facts_source: FactsSource::Alpaca,
            scanned: 13_104,
            ranked: 2,
            unrankable: 41,
            dropped_non_equity: 905,
            facts_as_of: NaiveDate::from_ymd_opt(2026, 10, 16),
            halts_read_at_ns: None,
            halted_now: None,
            spec: None,
            rows: Vec::new(),
        }
    }

    /// The counts are the honesty of the board: an empty `rows` with a large
    /// `unrankable` is a different statement from an empty `rows` with zero.
    #[test]
    fn the_document_carries_its_own_provenance() {
        let json = serde_json::to_string(&doc()).unwrap();

        assert!(json.contains(r#""window":"afterhours""#), "{json}");
        assert!(json.contains(r#""feed":"sip""#), "{json}");
        assert!(json.contains(r#""full_tape":true"#), "{json}");
        assert!(json.contains(r#""facts_source":"alpaca""#), "{json}");
        let massive = ScanDocument {
            facts_source: FactsSource::Massive,
            ..doc()
        };
        let json_m = serde_json::to_string(&massive).unwrap();
        assert!(json_m.contains(r#""facts_source":"massive""#), "{json_m}");
        assert!(json.contains(r#""scanned":13104"#), "{json}");
        assert!(json.contains(r#""unrankable":41"#), "{json}");
        assert!(json.contains(r#""dropped_non_equity":905"#), "{json}");
        assert!(json.contains(r#""facts_as_of":"2026-10-16""#), "{json}");
        assert!(
            json.contains(r#""generated_at_ns":1755600000000000000"#),
            "{json}"
        );
    }

    /// Each window's board lands under its own key, never another's.
    #[test]
    fn a_board_is_stored_under_its_own_windows_key() {
        for window in Window::ALL {
            let (key, json) = encode(&ScanDocument { window, ..doc() }).unwrap();

            assert_eq!(key, window.key());
            assert!(json.contains(&format!(r#""window":"{}""#, window.as_str())));
        }
    }

    /// A spec's board lands under its own key, beside the window's default
    /// one, and carries its counts; the default board carries no `spec`.
    #[test]
    fn a_spec_board_is_stored_under_its_spec_key() {
        let spec = SpecInfo {
            name: "top-movers".into(),
            title: "Top movers".into(),
            description: "d".into(),
            matched: 7,
            unmeasured: 2,
            volume_read_for: 450,
        };
        let (key, json) = encode(&ScanDocument {
            window: Window::Regular,
            spec: Some(spec),
            ..doc()
        })
        .unwrap();
        assert_eq!(key, "scan:regular:spec:top-movers");
        assert!(json.contains(r#""spec":{"name":"top-movers""#), "{json}");
        assert!(json.contains(r#""unmeasured":2"#), "{json}");
        let (_, plain) = encode(&doc()).unwrap();
        assert!(!plain.contains(r#""spec""#), "{plain}");
    }

    /// A nanosecond timestamp exceeds f64's integer precision, so it must not
    /// be re-encoded through one.
    #[test]
    fn the_timestamp_keeps_nanosecond_precision() {
        let json = serde_json::to_string(&doc()).unwrap();
        let back: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(
            back["generated_at_ns"].as_i64(),
            Some(1_755_600_000_000_000_000)
        );
    }
}
