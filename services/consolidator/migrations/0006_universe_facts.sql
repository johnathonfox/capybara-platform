-- Issue #226: nightly reference data for the scanner's universe, one row per
-- symbol, written by the `universe-facts` CronJob (tools/universe-facts),
-- which replaces every row in one transaction each run.
--
-- `symbol` is a VENDOR symbol (Alpaca's spelling), not an instrument id:
-- nothing here can be traded. Every fact a vendor does not send is NULL,
-- never zero: an ETF has no market cap, and a missing cap is not a nano-cap.
CREATE TABLE IF NOT EXISTS universe_facts (
    symbol             TEXT PRIMARY KEY,
    -- Alpaca's venue (NASDAQ, NYSE, ARCA, BATS, AMEX).
    exchange           TEXT NOT NULL,
    -- Massive's security type as sent (CS, ETF, ADRC, PFD, UNIT, WARRANT,
    -- RIGHT, ...). UNIT covers partnership units as well as SPAC units;
    -- sic_code 6770 (blank checks) marks the SPACs.
    asset_class        TEXT,
    market_cap_usd     NUMERIC,
    -- The share class's own count (BRK.B's, not Berkshire's).
    shares_outstanding BIGINT,
    -- nano < $50M, micro < $300M, small < $2B, mid < $10B, large.
    cap_tier           TEXT,
    sic_code           TEXT,
    -- Mean daily volume over the 20 sessions ending `as_of`; NULL unless the
    -- symbol printed in all 20.
    adv20              NUMERIC,
    -- The newest session the run found in Massive's grouped daily bars.
    as_of              DATE NOT NULL,
    computed_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
