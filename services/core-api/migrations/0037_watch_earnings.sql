-- The constituents' earnings (operator 2026-11-30: earnings first; revenue,
-- margins and valuation backlogged). Finnhub's calendar, refreshed by
-- index-watch: estimates before a report, actuals once it is out. One row per
-- symbol and report date; a re-read replaces it.
CREATE TABLE IF NOT EXISTS watch_earnings (
    symbol            TEXT NOT NULL,
    date              DATE NOT NULL,
    time              TEXT NOT NULL,
    eps_estimate      NUMERIC,
    eps_actual        NUMERIC,
    revenue_estimate  NUMERIC,
    revenue_actual    NUMERIC,
    fiscal_quarter    BIGINT,
    fiscal_year       BIGINT,
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (symbol, date)
);
CREATE INDEX IF NOT EXISTS watch_earnings_date_idx ON watch_earnings (date);
