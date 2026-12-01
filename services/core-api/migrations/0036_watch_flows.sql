-- SOXL's and SOXS's flows (operator 2026-11-30: "it's fine to look at the
-- trading volumes, and shorts"; "look at soxs flows too"). FINRA's daily
-- short-sale volume: off-exchange trades only (the TRFs and the ADF), not
-- short interest. One row per trade date and symbol.
CREATE TABLE IF NOT EXISTS watch_short_volume (
    day                  DATE NOT NULL,
    symbol               TEXT NOT NULL,
    short_volume         BIGINT NOT NULL,
    short_exempt_volume  BIGINT NOT NULL,
    total_volume         BIGINT NOT NULL,
    received_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (day, symbol)
);
CREATE INDEX IF NOT EXISTS watch_short_volume_symbol_idx ON watch_short_volume (symbol, day DESC);

-- Which definition of the sweep source wrote each read (the
-- pre-registration's versions): 1 read SOXL's price, 2 read the
-- constituents only, 3 adds the funds' flows. Rows before this column were
-- version 1 or 2; 2 is their default, and the brief still drops any of
-- them that names the fund.
ALTER TABLE watch_sweeps ADD COLUMN IF NOT EXISTS version INTEGER NOT NULL DEFAULT 2;
