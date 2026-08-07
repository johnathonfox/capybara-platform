//! Shared wall-clock helper. Every service that needs `ts_recv_ns` or a
//! similar "now, in Unix nanoseconds" stamp should use this instead of
//! re-deriving it locally (CLAUDE.md: every market message carries
//! `ts_recv_ns`, so this conversion happens in more than one crate).
use std::time::{SystemTime, UNIX_EPOCH};

/// Current wall-clock time as Unix nanoseconds. Falls back to `0` if the
/// system clock is set before the Unix epoch (practically never, but this
/// keeps the function infallible for call sites that just want a timestamp).
pub fn now_unix_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or_default()
}

/// Parse an RFC3339 timestamp to Unix nanoseconds.
///
/// Alpaca stamps activities and orders in RFC3339 with sub-second precision
/// (`2026-08-05T04:21:30.064828Z`), and everything downstream of the boundary
/// speaks `ts_ns`. Fallible on purpose: a vendor timestamp we cannot parse is a
/// row to skip and log, never one to silently date to the epoch — an
/// epoch-dated row would sort before every fill and change how FIFO matches it.
pub fn rfc3339_to_unix_ns(s: &str) -> Result<i64, String> {
    let dt = chrono::DateTime::parse_from_rfc3339(s).map_err(|e| e.to_string())?;
    dt.timestamp_nanos_opt()
        .ok_or_else(|| format!("timestamp out of nanosecond range: {s}"))
}

/// Render Unix nanoseconds as an RFC3339 UTC timestamp — the inverse of
/// [`rfc3339_to_unix_ns`], for vendor query parameters that take a date.
/// Infallible: `from_timestamp_nanos` accepts any `i64`.
pub fn unix_ns_to_rfc3339(ns: i64) -> String {
    chrono::DateTime::from_timestamp_nanos(ns).to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact CFEE timestamp measured against Alpaca paper on 2026-08-06.
    #[test]
    fn rfc3339_round_trips_a_real_vendor_timestamp() {
        let s = "2026-08-05T04:21:30.064828Z";
        let ns = rfc3339_to_unix_ns(s).unwrap();
        assert_eq!(ns, 1_785_903_690_064_828_000);
        assert_eq!(unix_ns_to_rfc3339(ns), s);
    }

    /// A non-UTC offset must normalise, not be read as if it were UTC.
    #[test]
    fn an_offset_timestamp_is_converted_to_utc() {
        let utc = rfc3339_to_unix_ns("2026-08-05T04:21:30Z").unwrap();
        let offset = rfc3339_to_unix_ns("2026-08-05T06:21:30+02:00").unwrap();
        assert_eq!(utc, offset);
    }

    /// Unparseable input is an ERROR, never a silent epoch-0 row.
    #[test]
    fn an_unparseable_timestamp_is_an_error() {
        assert!(rfc3339_to_unix_ns("not a timestamp").is_err());
        assert!(rfc3339_to_unix_ns("").is_err());
    }

    #[test]
    fn now_unix_ns_returns_a_plausible_recent_timestamp() {
        // 2020-01-01T00:00:00Z in ns — sanity floor so a clock regression
        // (e.g. epoch-0 fallback firing on a healthy clock) fails the test.
        const YEAR_2020_NS: i64 = 1_577_836_800_000_000_000;
        assert!(now_unix_ns() > YEAR_2020_NS);
    }
}
