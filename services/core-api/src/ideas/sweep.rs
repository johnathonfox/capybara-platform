//! Background expiry and lease recovery. Readers never depend on it — they
//! compute the effective status themselves — so a dead sweep makes the table
//! stale, never wrong on screen.
use std::time::Duration;

use sqlx::PgPool;

pub async fn run(pool: PgPool, interval: Duration, max_attempts: i16) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match super::db::sweep(&pool, max_attempts).await {
            Ok(c) => {
                if c != super::db::SweepCounts::default() {
                    tracing::info!(
                        expired = c.expired,
                        context_lapsed = c.context_lapsed,
                        analyze_lapsed = c.analyze_lapsed,
                        "trade idea sweep"
                    );
                }
                metrics::counter!("ideas_expired_total").increment(c.expired);
                metrics::counter!("ideas_lease_lapsed_total")
                    .increment(c.context_lapsed + c.analyze_lapsed);
                metrics::gauge!("ideas_sweep_last_ok_unix")
                    .set(chrono::Utc::now().timestamp() as f64);
            }
            Err(e) => tracing::error!(error = %e, "trade idea sweep failed"),
        }
    }
}
