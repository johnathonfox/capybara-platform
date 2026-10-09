//! The brief sweep: expire queued briefs nobody claimed, and resolve
//! authoring briefs whose lease lapsed (`db::sweep`).
use std::time::Duration;

use sqlx::PgPool;

pub async fn run(pool: PgPool, interval: Duration, max_attempts: i16) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match super::db::sweep(&pool, max_attempts).await {
            Ok(s) => {
                if s != super::db::SweepStats::default() {
                    tracing::info!(
                        expired = s.expired,
                        lapsed = s.lapsed,
                        "strategy brief sweep"
                    );
                }
                metrics::counter!("briefs_expired_total").increment(s.expired);
                metrics::counter!("briefs_lease_lapsed_total").increment(s.lapsed);
                metrics::gauge!("briefs_sweep_last_ok_unix")
                    .set(chrono::Utc::now().timestamp() as f64);
            }
            Err(e) => tracing::error!(error = %e, "strategy brief sweep failed"),
        }
    }
}
