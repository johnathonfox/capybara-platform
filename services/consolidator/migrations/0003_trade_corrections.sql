-- #113: vendor amendments to trades already stored (Alpaca stream `c` / `x`).
--
-- md.trade_corrections.v1 -> md_trade_corrections. Each row names the print it
-- amends by md_trades' own unique key (ts_event, instrument_id, source, seq),
-- so applying it is a keyed delete (and, for a correction, a keyed insert of
-- the replacement). `corrections::apply_window` does that, then re-derives the
-- md_bars_1m rows of the minutes involved from the corrected md_trades.
--
-- Rows are KEPT after they are applied. That is what makes applying them
-- order-independent: a correction can land before the print it names, or
-- before that minute's bar, and whichever of the trade, bar or correction
-- flush commits last re-applies it.
--
-- A plain table, not a hypertable: corrections are rare (a handful a day), and
-- the lookups are by ts_event window, which the primary key's leading column
-- serves.
CREATE TABLE IF NOT EXISTS md_trade_corrections (
    ts_event        timestamptz   NOT NULL,
    instrument_id   text          NOT NULL,
    source          smallint      NOT NULL,
    ts_event_ns     bigint        NOT NULL,
    ts_recv_ns      bigint        NOT NULL,
    -- market.v1.TradeCorrectionKind: 1 CORRECTED, 2 CANCELED, 3 ERRORED.
    kind            smallint      NOT NULL CHECK (kind IN (1, 2, 3)),
    orig_seq        numeric(20,0) NOT NULL,
    orig_price      numeric       NOT NULL,
    orig_size       numeric       NOT NULL,
    -- CORRECTED only.
    corrected_seq   numeric(20,0),
    corrected_price numeric,
    corrected_size  numeric,
    PRIMARY KEY (ts_event, instrument_id, source, orig_seq),
    CHECK ((kind = 1) = (corrected_seq IS NOT NULL
                         AND corrected_price IS NOT NULL
                         AND corrected_size IS NOT NULL))
);
