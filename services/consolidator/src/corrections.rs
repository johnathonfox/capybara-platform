//! Applying vendor trade corrections and cancels to stored market data (#113).
//!
//! A correction names a print by md_trades' unique key. Applying it:
//!   1. deletes every stored print a correction or cancel names;
//!   2. inserts each correction's replacement print (unless a LATER correction
//!      amends that replacement in turn);
//!   3. re-derives the md_bars_1m row of every minute that has a correction,
//!      from the md_trades rows that are left.
//!
//! All three steps are idempotent, so `apply_window` is called after EVERY
//! flush that could interact with a correction — the correction flush itself,
//! the trade flush, and the bar flush — over that batch's time window. Each
//! caller runs it after its own insert commits, so whichever of the three
//! lands last sees the other two (read committed) and the end state does not
//! depend on arrival order.
//!
//! What this does NOT touch: bars already published on `md.bars.1m.v1`. A bot
//! that acted on a minute before the vendor busted a print in it acted on what
//! the tape said at the time; the bus is a record of that, and rewriting it
//! would make a live decision unreproducible. Storage is what backtests, the
//! factory and bot warm-up read, and that is what gets corrected.
//!
//! Step 3 only rewrites a bar that md_trades can actually rebuild. A bar is
//! "backed" when its `trade_count` equals the number of prints stored for its
//! minute, either before (`n + busts`) or after (`n`) this minute's busts are
//! removed. A bar that came from elsewhere — `tools/backfill` writes REST bars
//! with no md_trades beneath them — fails that test and is left alone, because
//! rebuilding it from a partial trade set would be a worse bar than the one
//! with a single bad print in it.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// The corrections in the window: `$1`/`$2` are the first and last instants
/// on every statement in this module, widened to whole minutes. A macro, not a
/// `const`, so `concat!` can splice it.
macro_rules! window {
    () => {
        "c.ts_event >= date_trunc('minute', $1::timestamptz) \
         AND c.ts_event < date_trunc('minute', $2::timestamptz) + interval '1 minute'"
    };
}

/// Per corrected minute: the busts in it, and the OHLCV of what md_trades now
/// holds for it. Open/close order by exchange time, then seq.
macro_rules! minutes {
    () => {
        concat!(
            "WITH m AS ( \
               SELECT c.instrument_id, c.source, date_trunc('minute', c.ts_event) AS ts_open, \
                      count(*) FILTER (WHERE c.kind IN (2, 3)) AS busts \
               FROM md_trade_corrections c WHERE ",
            window!(),
            " GROUP BY 1, 2, 3), \
             agg AS ( \
               SELECT m.instrument_id, m.source, m.ts_open, m.busts, count(t.seq) AS n, \
                      (array_agg(t.price ORDER BY t.ts_event_ns, t.seq) \
                         FILTER (WHERE t.seq IS NOT NULL))[1] AS open, \
                      max(t.price) AS high, min(t.price) AS low, \
                      (array_agg(t.price ORDER BY t.ts_event_ns DESC, t.seq DESC) \
                         FILTER (WHERE t.seq IS NOT NULL))[1] AS close, \
                      sum(t.size) AS volume \
               FROM m LEFT JOIN md_trades t \
                 ON t.instrument_id = m.instrument_id AND t.source = m.source \
                AND t.ts_event >= m.ts_open AND t.ts_event < m.ts_open + interval '1 minute' \
               GROUP BY 1, 2, 3, 4) "
        )
    };
}

const ANY_IN_WINDOW: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM md_trade_corrections c WHERE ",
    window!(),
    ")"
);

const REMOVE_AMENDED: &str = concat!(
    "DELETE FROM md_trades t USING md_trade_corrections c \
     WHERE t.ts_event = c.ts_event AND t.instrument_id = c.instrument_id \
       AND t.source = c.source AND t.seq = c.orig_seq AND ",
    window!()
);

const INSERT_REPLACEMENTS: &str = concat!(
    "INSERT INTO md_trades \
       (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq) \
     SELECT c.ts_event, c.instrument_id, c.source, c.ts_event_ns, c.ts_recv_ns, \
            c.corrected_price, c.corrected_size, c.corrected_seq \
     FROM md_trade_corrections c \
     WHERE c.kind = 1 AND ",
    window!(),
    " AND NOT EXISTS (SELECT 1 FROM md_trade_corrections later \
          WHERE later.ts_event = c.ts_event AND later.instrument_id = c.instrument_id \
            AND later.source = c.source AND later.orig_seq = c.corrected_seq \
            AND later.ts_recv_ns > c.ts_recv_ns) \
     ON CONFLICT DO NOTHING"
);

const REDERIVE_BARS: &str = concat!(
    minutes!(),
    "UPDATE md_bars_1m b \
     SET open = agg.open, high = agg.high, low = agg.low, close = agg.close, \
         volume = agg.volume, trade_count = agg.n \
     FROM agg \
     WHERE b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND agg.n > 0 AND b.trade_count IN (agg.n, agg.n + agg.busts)"
);

/// A minute whose every print was busted has no bar at all.
const DROP_EMPTIED_BARS: &str = concat!(
    minutes!(),
    "DELETE FROM md_bars_1m b USING agg \
     WHERE b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND agg.n = 0 AND b.trade_count <= agg.busts"
);

/// Apply every correction whose ORIGINAL print falls in the minutes spanning
/// `first..=last`.
pub async fn apply_window(
    pool: &PgPool,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    // Corrections are rare; the common case is one indexed probe and out.
    let any: bool = sqlx::query_scalar(ANY_IN_WINDOW)
        .bind(first)
        .bind(last)
        .fetch_one(pool)
        .await?;
    if !any {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for statement in [
        REMOVE_AMENDED,
        INSERT_REPLACEMENTS,
        REDERIVE_BARS,
        DROP_EMPTIED_BARS,
    ] {
        sqlx::query(statement)
            .bind(first)
            .bind(last)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

/// `apply_window` over the span of `instants`; a no-op for an empty batch.
pub async fn apply_for(
    pool: &PgPool,
    instants: impl Iterator<Item = DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    let mut span: Option<(DateTime<Utc>, DateTime<Utc>)> = None;
    for at in instants {
        span = Some(match span {
            None => (at, at),
            Some((lo, hi)) => (lo.min(at), hi.max(at)),
        });
    }
    match span {
        Some((first, last)) => apply_window(pool, first, last).await,
        None => Ok(()),
    }
}
