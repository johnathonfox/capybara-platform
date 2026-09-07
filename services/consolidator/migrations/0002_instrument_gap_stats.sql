-- F-11: per-instrument overnight gap percentiles, derived from md_bars_1m by
-- tools/gap-stats and read by core-api's risk path.
--
-- NOT a hypertable, unlike everything in 0001. This is one row per instrument,
-- rewritten in place by each run of the stats job — a current-state table, not
-- a time series. Making it a hypertable would accumulate a row per run and
-- force every reader to hunt for the newest.
--
-- The percentiles are `numeric`, not `double precision`, and that is
-- load-bearing rather than fussy: they get multiplied by a position's notional
-- to produce the dollar figure that decides whether an order is refused. A
-- float here would put an order gate back on binary floating point, which is
-- the rule this repo does not bend (CLAUDE.md principle #4).
--
-- Percentages are stored SIGNED and negative for a downward gap — SOXL's p1 is
-- about -14.44. Callers take the magnitude when computing a loss; keeping the
-- sign means the row still reads as what it measured.
CREATE TABLE IF NOT EXISTS instrument_gap_stats (
    instrument_id   text        PRIMARY KEY,
    -- Number of overnight gaps observed, NOT the number of bars read. A caller
    -- refuses to trust a thin sample, so this has to mean what it says.
    sample_count    int         NOT NULL,
    window_start_ns bigint      NOT NULL,
    window_end_ns   bigint      NOT NULL,
    p1_gap_pct      numeric     NOT NULL,
    p5_gap_pct      numeric     NOT NULL,
    p50_gap_pct     numeric     NOT NULL,
    -- Freshness is a correctness input, not metadata: if the stats job stops,
    -- every instrument must decay to "unknown" rather than silently keep
    -- gating orders on a stale distribution.
    computed_at     timestamptz NOT NULL DEFAULT now()
);
