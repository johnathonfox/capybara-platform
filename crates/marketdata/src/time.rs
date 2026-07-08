//! Timestamp parsing. Every market message carries `ts_event_ns` (exchange
//! clock) and `ts_recv_ns` (ours) as Unix nanoseconds. Alpaca sends RFC3339
//! with a trailing `Z` and up to nanosecond precision; chrono accepts the `Z`
//! that Python's `fromisoformat` rejected (LESSONS §5), so no substitution is
//! needed.

use chrono::DateTime;
use thiserror::Error;

/// A vendor timestamp could not be parsed to Unix nanoseconds.
#[derive(Debug, Error)]
pub enum TimeError {
    #[error("invalid RFC3339 timestamp {value:?}: {source}")]
    Parse {
        value: String,
        #[source]
        source: chrono::ParseError,
    },
    #[error("timestamp {0:?} is out of nanosecond range")]
    OutOfRange(String),
}

/// Parse an RFC3339 timestamp to Unix nanoseconds.
pub fn rfc3339_to_unix_ns(value: &str) -> Result<i64, TimeError> {
    let dt = DateTime::parse_from_rfc3339(value).map_err(|source| TimeError::Parse {
        value: value.to_string(),
        source,
    })?;
    dt.timestamp_nanos_opt()
        .ok_or_else(|| TimeError::OutOfRange(value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nanosecond_precision_with_trailing_z() {
        // 2024-01-02T09:30:00Z = 1704187800 s
        let ns = rfc3339_to_unix_ns("2024-01-02T09:30:00.123456789Z").unwrap();
        assert_eq!(ns, 1_704_187_800_123_456_789);
    }

    #[test]
    fn parses_whole_second_timestamp() {
        let ns = rfc3339_to_unix_ns("2024-01-02T09:30:00Z").unwrap();
        assert_eq!(ns, 1_704_187_800_000_000_000);
    }

    #[test]
    fn rejects_garbage() {
        assert!(rfc3339_to_unix_ns("not-a-timestamp").is_err());
    }
}
