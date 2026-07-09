//! Pure pacing math for `tools/replay`: how long to sleep between two
//! consecutive captured frames so replay reproduces the captured cadence (at
//! 1x) or a scaled/unbounded version of it (Nx / max mode).

/// Nanoseconds to sleep before emitting the frame captured at `cur_ns`, given
/// the previous frame was captured at `prev_ns` and playback runs at `speed`x.
///
/// `speed == 0.0` means "as fast as possible" (max mode) and always returns
/// `0`, matching the `REPLAY_SPEED=0`/`max` config convention. A negative or
/// zero captured delta (out-of-order or duplicate `ts_recv_ns`) clamps to `0`
/// rather than producing a negative sleep.
pub fn delay_ns(prev_ns: i64, cur_ns: i64, speed: f64) -> u64 {
    if speed <= 0.0 {
        return 0;
    }
    let delta_ns = (cur_ns - prev_ns).max(0) as f64;
    (delta_ns / speed).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_speed_returns_the_raw_delta() {
        assert_eq!(delay_ns(1_000, 1_500, 1.0), 500);
    }

    #[test]
    fn double_speed_halves_the_delay() {
        assert_eq!(delay_ns(1_000, 2_000, 2.0), 500);
    }

    #[test]
    fn zero_speed_is_max_mode_with_no_delay() {
        assert_eq!(delay_ns(1_000, 1_000_000_000, 0.0), 0);
    }

    #[test]
    fn negative_delta_clamps_to_zero() {
        // Out-of-order captured timestamps must never produce a negative sleep.
        assert_eq!(delay_ns(2_000, 1_000, 1.0), 0);
    }
}
