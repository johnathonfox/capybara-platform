//! SNTP clock-drift monitor. A background task samples an NTP server on an
//! interval and records the local clock offset; services surface it in
//! `/healthz` and fail readiness on skew. A wrong clock silently corrupts
//! bar alignment, latency accounting, and idempotency keys — so it is health.
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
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
}

/// Shared drift state, updated by a background sampler task.
pub struct ClockMonitor {
    offset_ms: AtomicI64,
    last_ok_unix: AtomicU64,
    ever_ok: AtomicBool,
    threshold_ms: i64,
    stale_after_secs: u64,
}

impl ClockMonitor {
    /// Spawn the sampler and return the shared monitor. Config: `NTP_SERVER`
    /// (default `pool.ntp.org:123`), `CLOCK_DRIFT_MAX_MS` (default 250),
    /// `CLOCK_SAMPLE_SECS` (default 60).
    pub fn spawn() -> Arc<Self> {
        let threshold_ms = crate::config::env_parse("CLOCK_DRIFT_MAX_MS", 250);
        let sample_secs: u64 = crate::config::env_parse("CLOCK_SAMPLE_SECS", 60);
        let server = crate::config::env_or("NTP_SERVER", "pool.ntp.org:123");
        let monitor = Arc::new(Self {
            offset_ms: AtomicI64::new(0),
            last_ok_unix: AtomicU64::new(0),
            ever_ok: AtomicBool::new(false),
            threshold_ms,
            stale_after_secs: sample_secs.saturating_mul(5).max(30),
        });
        let handle = monitor.clone();
        tokio::spawn(async move {
            loop {
                match query_offset_ms(&server).await {
                    Ok(offset) => {
                        handle.offset_ms.store(offset, Ordering::Relaxed);
                        handle.last_ok_unix.store(now_unix(), Ordering::Relaxed);
                        handle.ever_ok.store(true, Ordering::Relaxed);
                        metrics::gauge!("clock_offset_ms").set(offset as f64);
                        if offset.abs() > handle.threshold_ms {
                            tracing::warn!(
                                offset_ms = offset,
                                threshold_ms = handle.threshold_ms,
                                "clock drift exceeds threshold"
                            );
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

    /// Current drift status snapshot.
    pub fn status(&self) -> ClockStatus {
        if !self.ever_ok.load(Ordering::Relaxed) {
            return ClockStatus {
                state: ClockState::Unknown,
                offset_ms: None,
                checked_secs_ago: None,
                threshold_ms: self.threshold_ms,
            };
        }
        let offset = self.offset_ms.load(Ordering::Relaxed);
        let age = now_unix().saturating_sub(self.last_ok_unix.load(Ordering::Relaxed));
        let state = if age > self.stale_after_secs {
            ClockState::Stale
        } else if offset.abs() > self.threshold_ms {
            ClockState::Skewed
        } else {
            ClockState::Ok
        };
        ClockStatus {
            state,
            offset_ms: Some(offset),
            checked_secs_ago: Some(age),
            threshold_ms: self.threshold_ms,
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
}
