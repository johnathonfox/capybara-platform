-- Per-stock EPS history for /watch/:symbol (operator 2026-12-16). Finnhub's
-- /stock/earnings, read once a New York day per constituent by index-watch:
-- each fiscal quarter's EPS actual against estimate. `period` is the calendar
-- quarter Finnhub files it under, not the report date (watch_earnings has
-- that for recent reports). A re-read replaces the quarter's row.
CREATE TABLE IF NOT EXISTS watch_eps_surprises (
    symbol          TEXT NOT NULL,
    fiscal_year     BIGINT NOT NULL,
    fiscal_quarter  BIGINT NOT NULL,
    period          DATE NOT NULL,
    eps_estimate    NUMERIC,
    eps_actual      NUMERIC,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (symbol, fiscal_year, fiscal_quarter)
);
