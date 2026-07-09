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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_unix_ns_returns_a_plausible_recent_timestamp() {
        // 2020-01-01T00:00:00Z in ns — sanity floor so a clock regression
        // (e.g. epoch-0 fallback firing on a healthy clock) fails the test.
        const YEAR_2020_NS: i64 = 1_577_836_800_000_000_000;
        assert!(now_unix_ns() > YEAR_2020_NS);
    }
}
