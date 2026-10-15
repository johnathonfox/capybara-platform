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
//! Step 3 rebuilds (or drops) a bar only when md_trades holds at least
//! everything the bar was made of: the consolidator records
//! `emitted_trade_count` when it writes a bar, and the bar is touched only while
//! the count of DELIVERED prints stored for its minute (`replaces_seq IS NULL`,
//! amended or not, and able to add volume: `bar_volume`, `F-25`) is at least
//! that. Marking and replacing never change that
//! count. It can only GROW past the emitted count: the trade writer stores
//! prints the aggregator refused for an already-emitted minute (a late print, or
//! #155's reconnect backfill), and md_trades is then a superset of the bar, so a
//! rebuild from it is the more correct bar. A bar is dropped only when its
//! unamended prints no longer set a price or add volume, so late live prints
//! keep it. Skipped:
//!   - a bar without the count (a REST bar from tools/backfill): never touched;
//!   - a bar with FEWER delivered prints stored than it was emitted from (the
//!     trade writer lagging, or storage partial): a later trade flush
//!     re-applies.
//!
//! **Late prints rebuild their bar too, with no correction** (step 4,
//! `REBUILD_LATE`, BACKLOG `F-36`). Every trade and bar flush asks, for the
//! minutes it touched, whether md_trades holds MORE delivered prints than a
//! consolidator bar was emitted from, and if so rebuilds that bar by the same
//! rules. Until 2026-10-15 those prints reached the bar only if a correction
//! later touched the minute.
//!
//! Every skip in a correction window is counted
//! (`timescale_correction_bar_skipped_total{reason}`) and logged.
//!
//! **Readers of md_trades.** Amended prints are kept for lineage, so any raw
//! reader of md_trades that wants the tape as corrected MUST filter
//! `amended_kind IS NULL`. The one reader today is core-api's
//! `marketdata_feeds` (gap #59), which deliberately counts amended prints:
//! it asks what the feed delivered, not what the corrected tape says. It
//! excludes only the replacement rows a correction writes (`replaces_seq`).
//!
//! **Lineage.** md_trade_corrections keeps one row per amended print; a later
//! correction of the same print overwrites that row (newest `ts_recv_ns`
//! wins), so the table records the latest amendment, not every one. A
//! superseded replacement stays visible in md_trades, marked.
//!
//! Bars already published on `md.bars.1m.v1` are deliberately not rewritten:
//! a bot acted on what the tape said at the time. Storage — what backtests, the
//! factory and bot warm-up read — is what gets corrected.

use chrono::Timelike;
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

/// The same window, expressed on the STORED PRINT instead of the correction.
///
/// Logically redundant: `names_print!()` forces `t.ts_event = c.ts_event`, and
/// `window!()` already bounds `c.ts_event`, so this admits no row the join
/// would not already admit. It exists for the PLANNER. TimescaleDB excludes
/// chunks from constant bounds, never from a join condition, so without this
/// every statement below is planned against every chunk of `md_trades` —
/// including the compressed ones, which must be decompressed to be updated.
///
/// `F-17`, measured 2026-10-01: 32 chunks planned (30 compressed) to match a
/// corrections table of 7 rows, 182M dead tuples, 508 MiB/s of disk writes.
/// `docs/verification/2026-10-01-write-amplification-root-cause.md`.
///
/// **Plain bound parameters, deliberately — not `date_trunc($1)`.** The first
/// attempt mirrored `window!()` exactly, and it excluded nothing: `date_trunc`
/// on a `timestamptz` is STABLE (its answer depends on the session TimeZone),
/// so Postgres cannot fold it to a constant and TimescaleDB cannot exclude a
/// chunk from it. Measured: all 12 chunks still planned. The bounds are
/// therefore truncated and widened in Rust by `apply_window` and bound as
/// `$3`/`$4`, which a chunk's range check can use.
///
/// Widened by a minute on each side of `window!()`: a correction names a print
/// at the same instant, but the bar statements reach a whole minute from
/// `date_trunc`, and a bound that clipped a legitimate print would silently
/// drop an amendment. Chunks are days wide, so the slack costs no exclusion.
macro_rules! t_window {
    () => {
        "t.ts_event >= $3::timestamptz AND t.ts_event < $4::timestamptz"
    };
}

/// `t_window!()`'s bounds applied to a stored BAR's `ts_open`.
///
/// The same defect as `t_window!()`, one table over: `REDERIVE_BARS`,
/// `DROP_EMPTIED_BARS` and `SKIPPED_BARS` reach `md_bars_1m` through
/// `b.ts_open = agg.ts_open`, a join condition, so `md_bars_1m`'s **164
/// chunks** were all planned too. Found 2026-10-01 while verifying the
/// `md_trades` half of `F-17`: fixing only `t.ts_event` moved the churn from
/// `_hyper_1_*` (md_trades) to `_hyper_5_*` (md_bars_1m) rather than removing
/// it. A bar's `ts_open` is the minute containing its prints, so the same
/// `$3`/`$4` bounds hold.
macro_rules! b_window {
    () => {
        "b.ts_open >= $3::timestamptz AND b.ts_open < $4::timestamptz"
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
///
/// **By the aggregator's rules** (`F-25`, `marketdata::eligibility`): prices
/// come only from prints that may move them (`bar_price`), volume and the
/// trade count only from prints that may add to them (`bar_volume`). The
/// backing test counts `bar_volume` prints, because a bar's
/// `emitted_trade_count` is its trade count. A NULL flag is a row stored
/// before migration 0005, when every print moved every field, so it reads as
/// TRUE and those bars re-derive as they were built.
macro_rules! minutes {
    () => {
        concat!(
            "WITH m AS ( \
               SELECT DISTINCT c.instrument_id, c.source, date_trunc('minute', c.ts_event) AS ts_open \
               FROM md_trade_corrections c WHERE ",
            window!(),
            "), ",
            agg!()
        )
    };
}

/// `agg`, over whatever minutes the statement's own `m` names: the backing
/// count and the unamended OHLCV of each (see `minutes!()`).
macro_rules! agg {
    () => {
        concat!(
            "agg AS ( \
               SELECT m.instrument_id, m.source, m.ts_open, \
                      count(t.seq) FILTER (WHERE t.replaces_seq IS NULL \
                                             AND COALESCE(t.bar_volume, TRUE)) AS delivered, \
                      count(t.seq) FILTER (WHERE t.amended_kind IS NULL \
                                             AND COALESCE(t.bar_volume, TRUE)) AS n, \
                      (array_agg(t.price ORDER BY t.ts_event_ns, t.seq) \
                         FILTER (WHERE t.amended_kind IS NULL \
                                   AND COALESCE(t.bar_price, TRUE)))[1] AS open, \
                      max(t.price) FILTER (WHERE t.amended_kind IS NULL \
                                             AND COALESCE(t.bar_price, TRUE)) AS high, \
                      min(t.price) FILTER (WHERE t.amended_kind IS NULL \
                                             AND COALESCE(t.bar_price, TRUE)) AS low, \
                      (array_agg(t.price ORDER BY t.ts_event_ns DESC, t.seq DESC) \
                         FILTER (WHERE t.amended_kind IS NULL \
                                   AND COALESCE(t.bar_price, TRUE)))[1] AS close, \
                      sum(t.size) FILTER (WHERE t.amended_kind IS NULL \
                                            AND COALESCE(t.bar_volume, TRUE)) AS volume \
               FROM m LEFT JOIN md_trades t \
                 ON t.instrument_id = m.instrument_id AND t.source = m.source \
                AND t.ts_event >= m.ts_open AND t.ts_event < m.ts_open + interval '1 minute' \
                AND ",
            t_window!(),
            " \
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
    t_window!(),
    " AND ",
    window!()
);

/// Step 2a: a replacement a later correction of the same original superseded
/// (a different replacement id, or the original since busted) is marked too.
const MARK_SUPERSEDED: &str = concat!(
    "UPDATE md_trades t SET amended_kind = c.kind FROM md_trade_corrections c WHERE ",
    names_print!(),
    " AND t.replaces_seq = c.orig_seq AND (c.kind <> 1 OR t.seq <> c.corrected_seq) \
      AND t.amended_kind IS DISTINCT FROM c.kind AND ",
    t_window!(),
    " AND ",
    window!()
);

/// Step 2b: insert a correction's replacement, once its original is found.
///
/// The replacement keeps the original's conditions and bar eligibility
/// (`F-25`). Alpaca's correction also restates the conditions (`cc`), which
/// `TradeCorrection` does not carry yet; a correction that changes them is
/// rare, and keeping the original's is the reading that changes the bar
/// least.
const INSERT_REPLACEMENTS: &str = concat!(
    "INSERT INTO md_trades \
       (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq, \
        exchange, replaces_seq, conditions, tape, bar_price, bar_volume) \
     SELECT c.ts_event, c.instrument_id, c.source, c.ts_event_ns, c.ts_recv_ns, \
            c.corrected_price, c.corrected_size, c.corrected_seq, c.exchange, c.orig_seq, \
            t.conditions, t.tape, t.bar_price, t.bar_volume \
     FROM md_trade_corrections c JOIN md_trades t ON ",
    names_print!(),
    " AND t.seq = c.orig_seq AND t.amended_kind = 1 AND ",
    t_window!(),
    " WHERE c.kind = 1 AND ",
    window!(),
    " ON CONFLICT DO NOTHING"
);

/// Step 3a: rebuild a fully backed bar from its unamended prints. Only a
/// minute Alpaca would emit a bar for keeps one: a price set and volume
/// (`F-25`).
const REDERIVE_BARS: &str = concat!(
    minutes!(),
    "UPDATE md_bars_1m b \
     SET open = agg.open, high = agg.high, low = agg.low, close = agg.close, \
         volume = agg.volume, trade_count = agg.n \
     FROM agg \
     WHERE ",
    b_window!(),
    " AND b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND agg.delivered >= b.emitted_trade_count \
       AND agg.open IS NOT NULL AND agg.volume > 0"
);

/// Step 3b: a backed bar whose unamended prints no longer set a price, or no
/// longer add volume, has no bar at all (every print amended, or only
/// volume-only prints left; `F-25`). A late live print can keep it.
const DROP_EMPTIED_BARS: &str = concat!(
    minutes!(),
    "DELETE FROM md_bars_1m b USING agg \
     WHERE ",
    b_window!(),
    " AND b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND agg.delivered >= b.emitted_trade_count \
       AND (agg.open IS NULL OR COALESCE(agg.volume, 0) = 0)"
);

/// Corrected minutes whose stored bar step 3 could not touch, and why.
const SKIPPED_BARS: &str = concat!(
    minutes!(),
    "SELECT b.instrument_id, b.ts_open_ns, \
            CASE WHEN b.emitted_trade_count IS NULL THEN 'not_a_consolidator_bar' \
                 ELSE 'trades_not_all_stored' END AS reason, \
            b.emitted_trade_count, agg.delivered \
     FROM md_bars_1m b JOIN agg \
       ON ",
    b_window!(),
    " AND b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
      AND b.source = agg.source AND b.span = '1m' \
     WHERE b.emitted_trade_count IS NULL OR agg.delivered < b.emitted_trade_count"
);

/// Step 4, run by every trade and bar flush, not only a correction's (BACKLOG
/// `F-36`): rebuild a consolidator bar whose minute md_trades holds MORE
/// delivered prints for than the bar was emitted from. Those are prints the
/// aggregator refused because their minute had already closed: a late print,
/// or one a reconnect's REST backfill fetched after the minute closed. The
/// trade writer stores every one, so md_trades is a superset of the bar and
/// the rebuild, by the same rules as step 3a, is the bar of every print that
/// arrived. Until 2026-10-15 such a minute was rebuilt only if a correction
/// later touched it.
///
/// `delivered > emitted_trade_count` is the whole test. A bar written before
/// all of its prints were stored reads fewer (the writers are separate
/// consumers), a complete one reads equal, and both are left alone; the flush
/// that stores the rest runs this again. A bar already rebuilt is not written
/// again unless the prints changed it (`IS DISTINCT FROM`).
///
/// `$1`/`$2`/`$5`: the flushed minutes as instrument, source and `ts_open`
/// arrays; `$3`/`$4`: `t_bounds` over them, for chunk exclusion.
const REBUILD_LATE: &str = concat!(
    "WITH m AS ( \
       SELECT DISTINCT b.instrument_id, b.source, b.ts_open \
       FROM md_bars_1m b \
       JOIN unnest($1::text[], $2::smallint[], $5::timestamptz[]) AS k(instrument_id, source, ts_open) \
         ON b.instrument_id = k.instrument_id AND b.source = k.source AND b.ts_open = k.ts_open \
       WHERE b.span = '1m' AND b.emitted_trade_count IS NOT NULL AND ",
    b_window!(),
    "), ",
    agg!(),
    "UPDATE md_bars_1m b \
     SET open = agg.open, high = agg.high, low = agg.low, close = agg.close, \
         volume = agg.volume, trade_count = agg.n \
     FROM agg \
     WHERE ",
    b_window!(),
    " AND b.ts_open = agg.ts_open AND b.instrument_id = agg.instrument_id \
       AND b.source = agg.source AND b.span = '1m' \
       AND agg.delivered > b.emitted_trade_count \
       AND agg.open IS NOT NULL AND agg.volume > 0 \
       AND (b.open, b.high, b.low, b.close, b.volume, b.trade_count) \
           IS DISTINCT FROM (agg.open, agg.high, agg.low, agg.close, agg.volume, agg.n)"
);

/// The statements that reach `md_trades` and **do** get chunk exclusion,
/// exposed so `corrections_it.rs` can `EXPLAIN` each and assert it (`F-17`).
/// Not part of this module's behavioural API.
///
/// Each takes the same `$1`/`$2` window parameters as `apply_window`.
///
/// **`MARK_AMENDED` and `MARK_SUPERSEDED` are deliberately absent, and they
/// are the two that burn the disk.** Adding `t_window!()` to either makes a
/// correction against an **already-compressed chunk** match nothing —
/// `a_correction_applies_to_an_already_compressed_chunk` fails, while the other
/// 12 correctness tests still pass. So a constant `ts_event` bound on an
/// `UPDATE … FROM` that reaches a compressed chunk is not a free win the way it
/// is on a `SELECT`/`EXISTS`, and `F-17` stays open for those two with a
/// different fix needed. Measured and recorded 2026-10-01 in
/// `docs/verification/2026-10-01-write-amplification-root-cause.md`.
#[doc(hidden)]
pub const REBUILD_LATE_STATEMENT: &str = REBUILD_LATE;

#[doc(hidden)]
pub const MD_TRADES_STATEMENTS: &[(&str, &str)] = &[
    ("MARK_AMENDED", MARK_AMENDED),
    ("MARK_SUPERSEDED", MARK_SUPERSEDED),
    ("INSERT_REPLACEMENTS", INSERT_REPLACEMENTS),
    ("REDERIVE_BARS", REDERIVE_BARS),
    ("DROP_EMPTIED_BARS", DROP_EMPTIED_BARS),
];

const M_SKIPPED: &str = "timescale_correction_bar_skipped_total";
const M_LATE_REBUILT: &str = "timescale_late_print_bars_rebuilt_total";

/// A corrected minute whose stored bar could not be rebuilt or dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedBar {
    pub instrument_id: String,
    pub ts_open_ns: i64,
    /// `not_a_consolidator_bar` or `trades_not_all_stored`.
    pub reason: String,
}

/// `t_window!()`'s bounds for a `first..=last` correction window: truncated to
/// the minute, then widened a minute each side so no legitimate print is
/// clipped. Returned rather than inlined so the chunk-exclusion test can
/// reproduce exactly what production binds.
#[doc(hidden)]
pub fn t_bounds(first: DateTime<Utc>, last: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    (
        minute_of(first) - chrono::Duration::minutes(1),
        minute_of(last) + chrono::Duration::minutes(2),
    )
}

/// Apply every correction whose ORIGINAL print falls in the minutes spanning
/// `first..=last`. Returns the corrected minutes whose bar had to be skipped
/// (each also counted and logged).
pub async fn apply_window(
    pool: &PgPool,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
) -> Result<Vec<SkippedBar>, sqlx::Error> {
    // Corrections are rare; the common case is one indexed probe and out.
    let any: bool = sqlx::query_scalar(ANY_IN_WINDOW)
        .bind(first)
        .bind(last)
        .fetch_one(pool)
        .await?;
    if !any {
        return Ok(Vec::new());
    }
    // `t_window!()`'s bounds ($3/$4): the same window as `window!()`, truncated
    // to the minute and widened by one minute each side, computed HERE so the
    // planner sees constants. See `t_window!()` for why `date_trunc` in SQL
    // cannot do this.
    let (t_lo, t_hi) = t_bounds(first, last);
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
            .bind(t_lo)
            .bind(t_hi)
            .execute(&mut *tx)
            .await?;
    }
    let skipped: Vec<(String, i64, String, Option<i64>, i64)> = sqlx::query_as(SKIPPED_BARS)
        .bind(first)
        .bind(last)
        .bind(t_lo)
        .bind(t_hi)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut out = Vec::with_capacity(skipped.len());
    for (instrument_id, ts_open_ns, reason, emitted, delivered) in skipped {
        metrics::counter!(M_SKIPPED, "reason" => reason.clone()).increment(1);
        tracing::warn!(
            %instrument_id,
            ts_open_ns,
            %reason,
            emitted_trade_count = ?emitted,
            delivered_prints = delivered,
            "trade correction applied to md_trades but its bar was not rebuilt"
        );
        out.push(SkippedBar {
            instrument_id,
            ts_open_ns,
            reason,
        });
    }
    Ok(out)
}

/// `apply_window` over the span of `instants`; a no-op for an empty batch.
pub async fn apply_for(
    pool: &PgPool,
    instants: impl Iterator<Item = DateTime<Utc>>,
) -> Result<Vec<SkippedBar>, sqlx::Error> {
    let mut span: Option<(DateTime<Utc>, DateTime<Utc>)> = None;
    for at in instants {
        span = Some(match span {
            None => (at, at),
            Some((lo, hi)) => (lo.min(at), hi.max(at)),
        });
    }
    match span {
        Some((first, last)) => apply_window(pool, first, last).await,
        None => Ok(Vec::new()),
    }
}

/// The minute a print or bar instant falls in.
pub fn minute_of(at: DateTime<Utc>) -> DateTime<Utc> {
    at.with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(at)
}

/// Rebuild every consolidator bar among `minutes` (instrument, source, minute)
/// that md_trades holds more delivered prints for than it was emitted from
/// (`REBUILD_LATE`, BACKLOG `F-36`). Returns how many were rebuilt; each is
/// counted and logged. A no-op for an empty batch, and a single probe of
/// `md_bars_1m` when none of the minutes has a bar yet (a live flush's minute
/// is normally still open).
pub async fn rebuild_late(
    pool: &PgPool,
    minutes: impl Iterator<Item = (String, i16, DateTime<Utc>)>,
) -> Result<u64, sqlx::Error> {
    let keys: std::collections::BTreeSet<(String, i16, DateTime<Utc>)> = minutes
        .map(|(id, source, at)| (id, source, minute_of(at)))
        .collect();
    let (Some(first), Some(last)) = (
        keys.iter().map(|k| k.2).min(),
        keys.iter().map(|k| k.2).max(),
    ) else {
        return Ok(0);
    };
    let (t_lo, t_hi) = t_bounds(first, last);
    let (ids, sources, opens): (Vec<String>, Vec<i16>, Vec<DateTime<Utc>>) = keys.into_iter().fold(
        (Vec::new(), Vec::new(), Vec::new()),
        |(mut ids, mut sources, mut opens), (id, source, at)| {
            ids.push(id);
            sources.push(source);
            opens.push(at);
            (ids, sources, opens)
        },
    );
    let rebuilt = sqlx::query(REBUILD_LATE)
        .bind(&ids)
        .bind(&sources)
        .bind(t_lo)
        .bind(t_hi)
        .bind(&opens)
        .execute(pool)
        .await?
        .rows_affected();
    if rebuilt > 0 {
        metrics::counter!(M_LATE_REBUILT).increment(rebuilt);
        tracing::info!(
            rebuilt,
            first = %first,
            last = %last,
            "bars rebuilt from prints that arrived after their minute closed (F-36)"
        );
    }
    Ok(rebuilt)
}
