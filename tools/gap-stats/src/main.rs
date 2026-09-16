//! Recompute `instrument_gap_stats` for every equity in the registry.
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
use gap_stats::gap::{overnight_gaps, percentiles};
use gap_stats::sessions::{sessions_from_bars, Bar};

/// How far back to measure. Two years is what `F-11` measured over; three is
/// what the local spine happens to hold. Longer is better for a 1st percentile
/// — it is a tail statistic, and a short window has almost no tail.
const LOOKBACK_NS: i64 = 3 * 365 * 24 * 60 * 60 * 1_000_000_000;

#[tokio::main]
async fn main() -> Result<()> {
    common::telemetry::init();
    let cfg = marketdata_store::PgConfig::from_env();
    let pool = marketdata_store::connect(&cfg)
        .await
        .context("connect marketdata")?;
    let registry = contracts::registry::Registry::load_default().context("load registry")?;

    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as i64;
    let from_ns = now_ns - LOOKBACK_NS;

    let mut written = 0usize;
    for instrument in registry.iter() {
        if matches!(
            instrument.asset_class,
            contracts::registry::AssetClass::Crypto
        ) {
            continue;
        }
        // `Session::Any`: the regular-hours filter belongs in
        // `sessions_from_bars`, which needs to SEE the extended-hours bars in
        // order to exclude them. Filtering here as well would work, but would
        // put the session definition in two places -- the drift this repo's
        // `common::session` exists to prevent.
        let bars = marketdata_store::fetch_bars(
            &pool,
            &instrument.id,
            "1m",
            None,
            common::session::Session::Any,
            from_ns,
            now_ns,
        )
        .await
        .with_context(|| format!("fetch bars for {}", instrument.id))?;

        let bars: Vec<Bar> = bars
            .into_iter()
            .map(|b| Bar {
                ts_ns: b.ts_ns,
                open: b.open,
                close: b.close,
            })
            .collect();

        let sessions = sessions_from_bars(&bars);
        let gaps = overnight_gaps(&sessions);
        let Some(p) = percentiles(&gaps) else {
            // No row is left behind rather than a zero one. core-api reads the
            // absence as Unknown, which allows the order and is counted --
            // whereas a zero row would read as "this instrument never gaps".
            tracing::warn!(
                instrument = %instrument.id,
                bars = bars.len(),
                "no overnight gaps computed; leaving the row absent"
            );
            continue;
        };

        sqlx::query(
            "INSERT INTO instrument_gap_stats \
             (instrument_id, sample_count, window_start_ns, window_end_ns, \
              p1_gap_pct, p5_gap_pct, p50_gap_pct, p99_gap_pct, computed_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8, now()) \
             ON CONFLICT (instrument_id) DO UPDATE SET \
               sample_count = EXCLUDED.sample_count, \
               window_start_ns = EXCLUDED.window_start_ns, \
               window_end_ns = EXCLUDED.window_end_ns, \
               p1_gap_pct = EXCLUDED.p1_gap_pct, \
               p5_gap_pct = EXCLUDED.p5_gap_pct, \
               p50_gap_pct = EXCLUDED.p50_gap_pct, \
               p99_gap_pct = EXCLUDED.p99_gap_pct, \
               computed_at = now()",
        )
        .bind(&instrument.id)
        .bind(gaps.len() as i32)
        .bind(from_ns)
        .bind(now_ns)
        .bind(p.p1)
        .bind(p.p5)
        .bind(p.p50)
        .bind(p.p99)
        .execute(&pool)
        .await
        .with_context(|| format!("write stats for {}", instrument.id))?;

        tracing::info!(
            instrument = %instrument.id,
            sessions = sessions.len(),
            gaps = gaps.len(),
            p1 = %p.p1,
            p99 = %p.p99,
            "gap statistics written"
        );
        written += 1;
    }
    tracing::info!(instruments = written, "done");
    Ok(())
}
