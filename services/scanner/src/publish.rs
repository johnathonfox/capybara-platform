//! Publishing the scan: one Redis document, with a TTL.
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

use crate::rank::ScanRow;

pub const SCAN_KEY: &str = "scan:premarket:latest";

#[derive(Debug, Clone, Serialize)]
pub struct ScanDocument {
    pub generated_at_ns: i64,
    /// The vendor feed this board was built from, carried so the UI can say
    /// so. On `iex` a pre-market scan sees ~0.65% of real volume.
    pub feed: String,
    pub full_tape: bool,
    /// Symbols the vendor answered for.
    pub scanned: usize,
    /// Rows on the board after ranking and truncation.
    pub ranked: usize,
    /// Symbols that could not be honestly ranked — no last trade, or no
    /// reference close. Published so "nothing gapped" and "we could not tell"
    /// stay distinguishable.
    pub unrankable: usize,
    /// Warrants, units and rights (and symbols outside the order path's
    /// grammar) left out of the universe before the scan (#225). Published so
    /// a board without them reads as a choice, not as missing data.
    pub dropped_non_equity: usize,
    pub rows: Vec<ScanRow>,
}

pub async fn publish(
    conn: &mut redis::aio::MultiplexedConnection,
    doc: &ScanDocument,
    ttl: Duration,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(doc)?;
    conn.set_ex::<_, _, ()>(SCAN_KEY, json, ttl.as_secs())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> ScanDocument {
        ScanDocument {
            generated_at_ns: 1_755_600_000_000_000_000,
            feed: "sip".to_string(),
            full_tape: true,
            scanned: 13_104,
            ranked: 2,
            unrankable: 41,
            dropped_non_equity: 905,
            rows: Vec::new(),
        }
    }

    /// The counts are the honesty of the board: an empty `rows` with a large
    /// `unrankable` is a different statement from an empty `rows` with zero.
    #[test]
    fn the_document_carries_its_own_provenance() {
        let json = serde_json::to_string(&doc()).unwrap();

        assert!(json.contains(r#""feed":"sip""#), "{json}");
        assert!(json.contains(r#""full_tape":true"#), "{json}");
        assert!(json.contains(r#""scanned":13104"#), "{json}");
        assert!(json.contains(r#""unrankable":41"#), "{json}");
        assert!(json.contains(r#""dropped_non_equity":905"#), "{json}");
        assert!(
            json.contains(r#""generated_at_ns":1755600000000000000"#),
            "{json}"
        );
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
