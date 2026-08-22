//! SNTP clock-drift monitor. A background task samples an NTP server on an
//! interval and records the local clock offset; services surface it in
//! `/healthz` and fail readiness on skew. A wrong clock silently corrupts
//! bar alignment, latency accounting, and idempotency keys — so it is health.
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::net::UdpSocket;

/// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
const NTP_FRAC: f64 = 4_294_967_296.0; // 2^32, fixed-point fraction denominator

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClockState {
    /// Synced within threshold.
    Ok,
    /// Offset exceeds the drift threshold — do not trade.
    Skewed,
    /// No successful sample yet (e.g. NTP unreachable).
    Unknown,
    /// Last successful sample is too old to trust.
    Stale,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClockStatus {
    pub state: ClockState,
    pub offset_ms: Option<i64>,
    pub checked_secs_ago: Option<u64>,
    pub threshold_ms: i64,
    /// Consecutive over-threshold samples so far. Reported even while the
    /// state is still `Ok`, so an operator can see a skew building rather than
    /// discovering it at the moment the pod leaves its Service.
    pub skewed_streak: u32,
    /// How many consecutive samples it takes to declare `Skewed`.
    pub skew_streak_required: u32,
}

/// Shared drift state, updated by a background sampler task.
pub struct ClockMonitor {
    offset_ms: AtomicI64,
    last_ok_unix: AtomicU64,
    ever_ok: AtomicBool,
    threshold_ms: i64,
    stale_after_secs: u64,
    /// Consecutive over-threshold samples. One bad sample must not be enough:
    /// see `skew_streak_required`.
    skewed_streak: AtomicU32,
    /// **Why a streak and not a single reading.** `NTP_SERVER` defaults to
    /// `pool.ntp.org`, a rotating set of volunteer servers reached over
    /// whatever network the host happens to have. On 2026-08-16 one sample
    /// came back 957ms on a host that `timedatectl` reported as synchronised;
    /// readiness is gated on this value, so core-api answered `/readyz` 503,
    /// left its Service, and every dependent call failed at the connection —
    /// it killed a factory cycle, and the same door closes on the order path
    /// and the UI. The kubelet had logged 66 such probe failures in 8 hours.
    ///
    /// A real clock skew does not heal itself between samples, so requiring
    /// consecutive readings costs at most `skew_streak_required *
    /// CLOCK_SAMPLE_SECS` of detection latency and removes the single-outlier
    /// outage entirely. The streak resets on one good sample rather than
    /// decaying, because a clock that reads correctly is correct now — the
    /// earlier readings were the measurement being wrong, not the clock.
    skew_streak_required: u32,
}

impl ClockMonitor {
    /// Spawn the sampler and return the shared monitor. Config: `NTP_SERVER`
    /// (default `pool.ntp.org:123`), `CLOCK_DRIFT_MAX_MS` (default 250),
    /// `CLOCK_SAMPLE_SECS` (default 60), `CLOCK_SKEW_CONSECUTIVE` (default 3).
    pub fn spawn() -> Arc<Self> {
        let threshold_ms = crate::config::env_parse("CLOCK_DRIFT_MAX_MS", 250);
        let sample_secs: u64 = crate::config::env_parse("CLOCK_SAMPLE_SECS", 60);
        let skew_streak_required: u32 =
            crate::config::env_parse("CLOCK_SKEW_CONSECUTIVE", 3).max(1);
        let server = crate::config::env_or("NTP_SERVER", "pool.ntp.org:123");
        let monitor = Self::with_config(threshold_ms, sample_secs, skew_streak_required);
        let handle = monitor.clone();
        tokio::spawn(async move {
            loop {
                match query_offset_ms(&server).await {
                    Ok(offset) => {
                        let streak = handle.record_sample(offset);
                        metrics::gauge!("clock_offset_ms").set(offset as f64);
                        metrics::gauge!("clock_skewed_streak").set(streak as f64);
                        if offset.abs() > handle.threshold_ms {
                            // Every over-threshold sample is worth a line, but
                            // only the one that actually pulls the service out
                            // of rotation is a warning — see
                            // `skew_streak_required`.
                            if streak >= handle.skew_streak_required {
                                tracing::warn!(
                                    offset_ms = offset,
                                    threshold_ms = handle.threshold_ms,
                                    streak,
                                    "clock drift exceeds threshold on consecutive samples; \
                                     the service is now unready"
                                );
                            } else {
                                tracing::info!(
                                    offset_ms = offset,
                                    threshold_ms = handle.threshold_ms,
                                    streak,
                                    required = handle.skew_streak_required,
                                    "clock drift exceeds threshold on one sample; \
                                     waiting for confirmation before going unready"
                                );
                            }
                        }
                    }
                    Err(e) => {
                        // Severity by CONSEQUENCE, not by the fact of a failure.
                        //
                        // `NTP_SERVER` defaults to `pool.ntp.org`, a rotating set
                        // of volunteer servers: a sample can draw a slow or
                        // unresponsive member and time out, and the next one 60s
                        // later succeeds. Measured in the k3d cluster on
                        // 2026-08-12, that happens roughly once every 10-25
                        // minutes while the clock stays synced to 1ms.
                        //
                        // Logging every one at `warn` produced a steady trickle
                        // of alarming lines describing a healthy system, on every
                        // service, forever. It cost a real investigation — the
                        // warnings read as "this cluster has no NTP" while
                        // /healthz reported `state: ok, offset_ms: 1` throughout
                        // — and warnings that are usually nothing are how
                        // operators learn to skip warnings.
                        //
                        // So: a failure that leaves a recent good sample intact
                        // is `debug`. A failure that leaves us Stale (nothing
                        // good in ~5 sample intervals) or Unknown (never synced)
                        // is `warn`, because only then is the drift guard
                        // actually blind.
                        let status = handle.status();
                        match status.state {
                            ClockState::Ok | ClockState::Skewed => tracing::debug!(
                                error = %e,
                                server = %server,
                                last_ok_secs_ago = status.checked_secs_ago,
                                "ntp sample failed; last good sample still current"
                            ),
                            ClockState::Stale | ClockState::Unknown => tracing::warn!(
                                error = %e,
                                server = %server,
                                state = ?status.state,
                                last_ok_secs_ago = status.checked_secs_ago,
                                "ntp sample failed and the clock is no longer verified; \
                                 drift can no longer be detected"
                            ),
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(sample_secs)).await;
            }
        });
        monitor
    }

    /// Build a monitor with no sampler attached. `spawn` is the production
    /// entry point; this exists so the state machine can be driven directly.
    fn with_config(threshold_ms: i64, sample_secs: u64, skew_streak_required: u32) -> Arc<Self> {
        Arc::new(Self {
            offset_ms: AtomicI64::new(0),
            last_ok_unix: AtomicU64::new(0),
            ever_ok: AtomicBool::new(false),
            threshold_ms,
            stale_after_secs: sample_secs.saturating_mul(5).max(30),
            skewed_streak: AtomicU32::new(0),
            skew_streak_required: skew_streak_required.max(1),
        })
    }

    /// Record one successful sample and return the resulting skew streak.
    fn record_sample(&self, offset: i64) -> u32 {
        self.offset_ms.store(offset, Ordering::Relaxed);
        self.last_ok_unix.store(now_unix(), Ordering::Relaxed);
        self.ever_ok.store(true, Ordering::Relaxed);
        if offset.abs() > self.threshold_ms {
            self.skewed_streak.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            self.skewed_streak.store(0, Ordering::Relaxed);
            0
        }
    }

    /// Current drift status snapshot.
    pub fn status(&self) -> ClockStatus {
        let streak = self.skewed_streak.load(Ordering::Relaxed);
        if !self.ever_ok.load(Ordering::Relaxed) {
            return ClockStatus {
                state: ClockState::Unknown,
                offset_ms: None,
                checked_secs_ago: None,
                threshold_ms: self.threshold_ms,
                skewed_streak: streak,
                skew_streak_required: self.skew_streak_required,
            };
        }
        let offset = self.offset_ms.load(Ordering::Relaxed);
        let age = now_unix().saturating_sub(self.last_ok_unix.load(Ordering::Relaxed));
        // Staleness first: a clock nobody has checked in ~5 intervals is not
        // trustworthy however clean the last streak was.
        let state = if age > self.stale_after_secs {
            ClockState::Stale
        } else if streak >= self.skew_streak_required {
            ClockState::Skewed
        } else {
            ClockState::Ok
        };
        ClockStatus {
            state,
            offset_ms: Some(offset),
            checked_secs_ago: Some(age),
            threshold_ms: self.threshold_ms,
            skewed_streak: streak,
            skew_streak_required: self.skew_streak_required,
        }
    }

    /// Readiness gate: a skewed clock must not serve trading traffic. Unknown
    /// (NTP unreachable) is allowed but logged — phase 0 runs on laptops/CI
    /// with no NTP egress.
    pub fn ready(&self) -> bool {
        self.status().state != ClockState::Skewed
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Simplified SNTP unicast: send a client packet, read the server transmit
/// timestamp, and compute the local offset.
async fn query_offset_ms(server: &str) -> anyhow::Result<i64> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    sock.connect(server).await?;
    let mut req = [0u8; 48];
    req[0] = 0x23; // LI=0, VN=4, Mode=3 (client)
    let t1 = unix_secs_f64();
    sock.send(&req).await?;
    let mut buf = [0u8; 48];
    let n = tokio::time::timeout(Duration::from_secs(3), sock.recv(&mut buf)).await??;
    let t4 = unix_secs_f64();
    anyhow::ensure!(n >= 48, "short ntp reply: {n} bytes");
    let secs = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) as u64;
    let frac = u32::from_be_bytes([buf[44], buf[45], buf[46], buf[47]]) as f64;
    anyhow::ensure!(secs >= NTP_UNIX_OFFSET, "invalid ntp timestamp");
    let server_secs = (secs - NTP_UNIX_OFFSET) as f64 + frac / NTP_FRAC;
    Ok(offset_ms(t1, server_secs, t4))
}

/// Pure offset computation (seconds in, milliseconds out): the SNTP estimate
/// `((T2 - T1) + (T3 - T4)) / 2` with the server transmit stamp as T2 and T3.
fn offset_ms(t1: f64, server: f64, t4: f64) -> i64 {
    (((server - t1) + (server - t4)) / 2.0 * 1000.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_zero_when_synced_and_symmetric() {
        // send at 100.0, recv at 100.2 (200ms RTT), server at the 100.1 midpoint
        assert_eq!(offset_ms(100.0, 100.1, 100.2), 0);
    }

    #[test]
    fn offset_negative_when_local_clock_is_ahead() {
        // server a full second behind the local midpoint -> ~-1000ms
        assert_eq!(offset_ms(200.0, 199.0, 200.2), -1100);
    }

    /// Threshold 250ms, and three consecutive skewed samples required before a
    /// service is taken out of its Service object.
    fn monitor() -> Arc<ClockMonitor> {
        ClockMonitor::with_config(250, 60, 3)
    }

    #[test]
    fn one_skewed_sample_does_not_take_the_service_out() {
        // The live failure of 2026-08-16: a single 957ms sample from a public
        // pool, on a host whose clock was synced, failed /readyz and dropped
        // core-api out of its Service.
        let m = monitor();
        m.record_sample(957);
        assert_eq!(m.status().state, ClockState::Ok);
        assert!(m.ready());
        // ...but the reading is still reported, not hidden.
        assert_eq!(m.status().offset_ms, Some(957));
        assert_eq!(m.status().skewed_streak, 1);
    }

    #[test]
    fn three_consecutive_skewed_samples_are_a_skewed_clock() {
        let m = monitor();
        m.record_sample(957);
        m.record_sample(-800);
        assert!(m.ready(), "two is still short of the required streak");
        m.record_sample(900);
        assert_eq!(m.status().state, ClockState::Skewed);
        assert!(!m.ready());
    }

    #[test]
    fn a_good_sample_clears_the_streak() {
        let m = monitor();
        m.record_sample(957);
        m.record_sample(957);
        m.record_sample(3); // real clock is fine; the outliers were samples
        m.record_sample(957);
        assert_eq!(m.status().state, ClockState::Ok);
        assert!(m.ready(), "the streak restarts, it does not resume");
        assert_eq!(m.status().skewed_streak, 1);
    }

    #[test]
    fn a_streak_of_one_is_the_old_behaviour() {
        let m = ClockMonitor::with_config(250, 60, 1);
        m.record_sample(957);
        assert_eq!(m.status().state, ClockState::Skewed);
        assert!(!m.ready());
    }

    #[test]
    fn staleness_outranks_a_clean_streak() {
        // A sample that never lands must not read as Ok forever just because
        // the last good one was under threshold.
        let m = monitor();
        m.record_sample(3);
        m.last_ok_unix
            .store(now_unix().saturating_sub(10_000), Ordering::Relaxed);
        assert_eq!(m.status().state, ClockState::Stale);
    }

    #[test]
    fn never_sampled_is_unknown_and_still_ready() {
        // Phase 0 runs on laptops and CI with no NTP egress.
        let m = monitor();
        assert_eq!(m.status().state, ClockState::Unknown);
        assert!(m.ready());
    }
}
