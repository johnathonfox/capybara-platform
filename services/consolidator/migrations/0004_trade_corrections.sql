-- #113: vendor amendments to trades already stored (Alpaca stream `c` / `x`).
-- Numbered 0004: 0003 belongs to #146 (instrument_gap_stats upside tail).
--
-- md.trade_corrections.v1 -> md_trade_corrections. `corrections::apply_window`
-- applies them to md_trades and re-derives the affected md_bars_1m rows. See
-- that module for the procedure; this file only holds the state it needs.

-- Which exchange printed a trade. Alpaca documents a trade id as "Trade ID sent
-- by the exchange" and promises nothing wider, so a correction names a print by
-- id AND exchange. Rows written before this column existed have NULL here, and a
-- correction never touches a row whose exchange it cannot confirm.
-- Nullable, no default: an in-place add on a compressed hypertable.
ALTER TABLE md_trades ADD COLUMN exchange text;

-- A print a correction amended is KEPT and marked, not deleted
-- (market.v1.TradeCorrectionKind: 1 CORRECTED, 2 CANCELED, 3 ERRORED). Readers
-- that want the tape as corrected filter `amended_kind IS NULL`.
ALTER TABLE md_trades ADD COLUMN amended_kind smallint;

-- On a replacement print a correction inserted: the `seq` of the print it
-- replaces. NULL on every print the feed itself delivered.
ALTER TABLE md_trades ADD COLUMN replaces_seq numeric(20,0);

-- How many trades the consolidator folded into this bar when it emitted it.
-- Set only by the consolidator's own bar writer; NULL on bars from anywhere else
-- (tools/backfill writes REST bars with no md_trades beneath them). A bar is
-- re-derived from md_trades only when md_trades holds exactly this many
-- delivered prints for its minute, and a NULL here means never.
ALTER TABLE md_bars_1m ADD COLUMN emitted_trade_count bigint;

-- Rows are KEPT after they are applied, which is what makes applying them
-- order-independent: a correction can land before the print it names, or before
-- that minute's bar, and whichever flush commits last re-applies it.
-- A plain table, not a hypertable: corrections are rare, and lookups are by
-- ts_event window, which the primary key's leading column serves.
CREATE TABLE md_trade_corrections (
    ts_event        timestamptz   NOT NULL,
    instrument_id   text          NOT NULL,
    source          smallint      NOT NULL,
    exchange        text          NOT NULL CHECK (exchange <> ''),
    ts_event_ns     bigint        NOT NULL,
    ts_recv_ns      bigint        NOT NULL,
    seq             numeric(20,0) NOT NULL,
    kind            smallint      NOT NULL CHECK (kind IN (1, 2, 3)),
    orig_seq        numeric(20,0) NOT NULL,
    orig_price      numeric       NOT NULL,
    orig_size       numeric       NOT NULL,
    -- CORRECTED only.
    corrected_seq   numeric(20,0),
    corrected_price numeric,
    corrected_size  numeric,
    PRIMARY KEY (ts_event, instrument_id, source, exchange, orig_seq),
    CHECK ((kind = 1) = (corrected_seq IS NOT NULL
                         AND corrected_price IS NOT NULL
                         AND corrected_size IS NOT NULL))
);
