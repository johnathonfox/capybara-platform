//! Applying vendor trade corrections and cancels to stored market data (#113).
//!
//! A correction names a print by `(ts_event, instrument_id, source, exchange,
//! seq)`. Alpaca documents a trade id as "Trade ID sent by the exchange" and
//! promises no wider uniqueness, so the exchange is part of the name: a print
//! whose stored exchange differs, or is unknown (rows from before migration
//! 0004), is never touched.
//!
//! Applying one:
//!   1. MARKS the named print (`amended_kind`); it is kept, never deleted;
//!   2. inserts a correction's replacement print (`replaces_seq`), only once
//!      the original has been found and marked, and marks a replacement a later
//!      correction of the same original superseded;
//!   3. re-derives the md_bars_1m row of every corrected minute from the
//!      unamended prints.
//!
//! All steps are idempotent, so `apply_window` runs after EVERY flush that can
//! interact with a correction — corrections, trades and bars — over that
//! batch's window. Each caller runs it after its own insert commits, so
//! whichever lands last sees the others (read committed) and the result does
//! not depend on arrival order.
//!
//! Step 3 rebuilds a bar only when md_trades provably holds everything the bar
//! was made of: the consolidator records `emitted_trade_count` when it writes a
//! bar, and a bar is rebuilt only while the count of DELIVERED prints stored for
//! its minute (`replaces_seq IS NULL`, amended or not) equals it. Marking and
//! replacing never change that count, so the test is the same before and after
//! any number of corrections. A bar without the count — a REST bar from
//! tools/backfill — is never rebuilt and never dropped; nor is a bar whose
//! trades have not all been stored yet (a later trade flush re-applies).
//!
//! Bars already published on `md.bars.1m.v1` are deliberately not rewritten:
//! a bot acted on what the tape said at the time. Storage — what backtests, the
//! factory and bot warm-up read — is what gets corrected.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// The corrections in the window: `$1`/`$2` are the first and last instants on
/// every statement in this module, widened to whole minutes. A macro, not a
/// `const`, so `concat!` can splice it.
macro_rules! window {
    () => {
        "c.ts_event >= date_trunc('minute', $1::timestamptz) \
         AND c.ts_event < date_trunc('minute', $2::timestamptz) + interval '1 minute'"
    };
}

/// A stored print `t` is the one correction `c` names.
macro_rules! names_print {
    () => {
        "t.ts_event = c.ts_event AND t.instrument_id = c.instrument_id \
         AND t.source = c.source AND t.exchange = c.exchange"
    };
}

/// Per corrected minute, what md_trades holds for it: how many delivered prints
/// (the backing test), and the OHLCV of the unamended ones. Open/close order by
/// exchange time, then seq.
macro_rules! minutes {
    () => {
        concat!(
            "WITH m AS ( \
               SELECT DISTINCT c.instrument_id, c.source, date_trunc('minute', c.ts_event) AS ts_open \
               FROM md_trade_corrections c WHERE ",
            window!(),
            "), \
             agg AS ( \
               SELECT m.instrument_id, m.source, m.ts_open, \
                      count(t.seq) FILTER (WHERE t.replaces_seq IS NULL) AS delivered, \
                      count(t.seq) FILTER (WHERE t.amended_kind IS NULL) AS n, \
                      (array_agg(t.price ORDER BY t.ts_event_ns, t.seq) \
                         FILTER (WHERE t.amended_kind IS NULL))[1] AS open, \
                      max(t.price) FILTER (WHERE t.amended_kind IS NULL) AS high, \
                      min(t.price) FILTER (WHERE t.amended_kind IS NULL) AS low, \
                      (array_agg(t.price ORDER BY t.ts_event_ns DESC, t.seq DESC) \
                         FILTER (WHERE t.amended_kind IS NULL))[1] AS close, \
                      sum(t.size) FILTER (WHERE t.amended_kind IS NULL) AS volume \
               FROM m LEFT JOIN md_trades t \
                 ON t.instrument_id = m.instrument_id AND t.source = m.source \
                AND t.ts_event >= m.ts_open AND t.ts_event < m.ts_open + interval '1 minute' \
               GROUP BY 1, 2, 3) "
        )
    };
}

const ANY_IN_WINDOW: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM md_trade_corrections c WHERE ",
    window!(),
    ")"
);

/// Step 1: mark each named print with the kind of amendment.
const MARK_AMENDED: &str = concat!(
    "UPDATE md_trades t SET amended_kind = c.kind FROM md_trade_corrections c WHERE ",
    names_print!(),
    " AND t.seq = c.orig_seq AND t.amended_kind IS DISTINCT FROM c.kind AND ",
    window!()
);

/// Step 2a: a replacement a later correction of the same original superseded
/// (a different replacement id, or the original since busted) is marked too.
const MARK_SUPERSEDED: &str = concat!(
    "UPDATE md_trades t SET amended_kind = c.kind FROM md_trade_corrections c WHERE ",
    names_print!(),
    " AND t.replaces_seq = c.orig_seq AND (c.kind <> 1 OR t.seq <> c.corrected_seq) \
      AND t.amended_kind IS DISTINCT FROM c.kind AND ",
    window!()
);

/// Step 2b: insert a correction's replacement, once its original is found.
const INSERT_REPLACEMENTS: &str = concat!(
    "INSERT INTO md_trades \
       (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq, \
        exchange, replaces_seq) \
     SELECT c.ts_event, c.instrument_id, c.source, c.ts_event_ns, c.ts_recv_ns, \
            c.corrected_price, c.corrected_size, c.corrected_seq, c.exchange, c.orig_seq \
     FROM md_trade_corrections c \
     WHERE c.kind = 1 AND ",
    window!(),
    " AND EXISTS (SELECT 1 FROM md_trades t WHERE ",
    names_print!(),
    " AND t.seq = c.orig_seq AND t.amended_kind = 1) \
     ON CONFLICT DO NOTHING"
);

/// Step 3a: rebuild a fully backed bar from its unamended prints.
const REDERIVE_BARS: &str = concat!(
    minutes!(),
    "UPDATE md_bars_1m b \
     SET open = agg.open, high = agg.high, low = agg.low, close = agg.close, \
         volume = agg.volume, trade_count = agg.n \
     FROM agg \
     WHERE b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND b.emitted_trade_count = agg.delivered AND agg.n > 0"
);

/// Step 3b: a fully backed bar whose every print was busted has no bar at all.
const DROP_EMPTIED_BARS: &str = concat!(
    minutes!(),
    "DELETE FROM md_bars_1m b USING agg \
     WHERE b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND b.emitted_trade_count = agg.delivered AND agg.n = 0"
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
        MARK_AMENDED,
        MARK_SUPERSEDED,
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
