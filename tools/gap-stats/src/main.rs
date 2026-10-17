//! Recompute `instrument_gap_stats` for every equity the platform covers: the
//! registry's US equities and the followed set (DECISIONS 23).
//!
//! A batch job: read bars, write one row per instrument, exit. Run on a
//! schedule; core-api reads the table through a TTL cache and never computes
//! any of this on the order path.
//!
//! Crypto is skipped rather than computed as zero. It trades continuously, so
//! there is no overnight gap — and core-api reports that as `NotApplicable`,
//! which is a correct answer rather than the absence of one. Writing a zero row
//! here would turn it into a confident claim that crypto cannot gap.

use anyhow::{Context, Result};
use gap_stats::measure::{measure_and_write, Measured};

#[tokio::main]
async fn main() -> Result<()> {
    common::telemetry::init();
    let cfg = marketdata_store::PgConfig::from_env();
    let pool = marketdata_store::connect(&cfg)
        .await
        .context("connect marketdata")?;
    let registry = contracts::registry::Registry::load_default().context("load registry")?;
    let followed = followed_or_none().await;
    let equities = followed_store::equities(&registry, &followed);

    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as i64;

    let mut written = 0usize;
    for id in &equities {
        match measure_and_write(&pool, id, now_ns).await? {
            Measured::Written {
                sessions,
                gaps,
                p1,
                p99,
            } => {
                tracing::info!(instrument = %id, sessions, gaps, p1 = %p1, p99 = %p99, "gap statistics written");
                written += 1;
            }
            Measured::NoGaps { bars } => {
                // No row is left behind rather than a zero one. core-api reads
                // the absence as Unknown -- whereas a zero row would read as
                // "this instrument never gaps".
                tracing::warn!(instrument = %id, bars, "no overnight gaps computed; leaving the row absent");
            }
        }
    }
    tracing::info!(instruments = written, followed = followed.len(), "done");
    Ok(())
}

/// The followed set, or none when the trading database cannot be read. The
/// registry's equities guard the order path today and must not lose their
/// statistics to that read; a followed equity keeps last night's row, which
/// core-api counts for 30 days.
async fn followed_or_none() -> Vec<String> {
    let read = async {
        let pool = followed_store::connect().await?;
        followed_store::followed_ids(&pool).await
    };
    match read.await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the followed equities; measuring the registry's equities only");
            Vec::new()
        }
    }
}
