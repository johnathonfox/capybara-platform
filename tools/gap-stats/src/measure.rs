//! One instrument's overnight-gap statistic: read its bars, reduce them to
//! sessions and gaps, and write its `instrument_gap_stats` row.
//!
//! The nightly run calls it for every equity it covers, and the history
//! loader (`backfill --load-followed`, #257) for each equity it has just
//! loaded, so a newly followed equity has a statistic within minutes rather
//! than at the next night's run.

use rust_decimal::Decimal;
use sqlx::PgPool;
use thiserror::Error;

use crate::gap::{overnight_gaps, percentiles};
use crate::sessions::{sessions_from_bars, Bar};

/// How far back to measure. Two years is what `F-11` measured over; three is
/// what the local spine happens to hold. Longer is better for a 1st percentile
/// — it is a tail statistic, and a short window has almost no tail.
pub const LOOKBACK_NS: i64 = 3 * 365 * 24 * 60 * 60 * 1_000_000_000;

#[derive(Debug, Error)]
pub enum MeasureError {
    #[error("fetch bars for {0}: {1}")]
    Bars(String, #[source] marketdata_store::MarketDataStoreError),
    #[error("write stats for {0}: {1}")]
    Write(String, #[source] sqlx::Error),
}

/// What was written for one instrument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Measured {
    Written {
        sessions: usize,
        gaps: usize,
        p1: Decimal,
        p99: Decimal,
    },
    /// No overnight gap could be computed from the stored bars, so no row is
    /// written rather than a zero one. core-api reads the absence as Unknown,
    /// whereas a zero row would read as "this instrument never gaps".
    NoGaps { bars: usize },
}

/// Measure `instrument_id` over `[now_ns - LOOKBACK_NS, now_ns)` and upsert
/// its row.
pub async fn measure_and_write(
    pool: &PgPool,
    instrument_id: &str,
    now_ns: i64,
) -> Result<Measured, MeasureError> {
    let from_ns = now_ns - LOOKBACK_NS;
    // `Session::Any`: the regular-hours filter belongs in
    // `sessions_from_bars`, which needs to SEE the extended-hours bars in
    // order to exclude them. Filtering here as well would work, but would
    // put the session definition in two places -- the drift this repo's
    // `common::session` exists to prevent.
    let bars = marketdata_store::fetch_bars(
        pool,
        instrument_id,
        "1m",
        None,
        common::session::Session::Any,
        from_ns,
        now_ns,
    )
    .await
    .map_err(|e| MeasureError::Bars(instrument_id.to_string(), e))?;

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
        return Ok(Measured::NoGaps { bars: bars.len() });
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
    .bind(instrument_id)
    .bind(gaps.len() as i32)
    .bind(from_ns)
    .bind(now_ns)
    .bind(p.p1)
    .bind(p.p5)
    .bind(p.p50)
    .bind(p.p99)
    .execute(pool)
    .await
    .map_err(|e| MeasureError::Write(instrument_id.to_string(), e))?;

    Ok(Measured::Written {
        sessions: sessions.len(),
        gaps: gaps.len(),
        p1: p.p1,
        p99: p.p99,
    })
}
