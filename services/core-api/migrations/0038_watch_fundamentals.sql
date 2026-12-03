-- The constituents' fundamentals (W11, operator 2026-11-30): Finnhub's basic
-- financials, read once a New York day by index-watch, for the daily brief
-- only. One row per symbol; a re-read replaces it. `raw` is Finnhub's
-- `metric` object as sent (numbers only), so a key read wrong can be fixed
-- from what is stored.
CREATE TABLE IF NOT EXISTS watch_fundamentals (
    symbol                        TEXT PRIMARY KEY,
    as_of                         DATE NOT NULL,
    revenue_growth_ttm_yoy        NUMERIC,
    revenue_growth_quarterly_yoy  NUMERIC,
    gross_margin_ttm              NUMERIC,
    operating_margin_ttm          NUMERIC,
    net_margin_ttm                NUMERIC,
    pe_ttm                        NUMERIC,
    ps_ttm                        NUMERIC,
    raw                           JSONB,
    updated_at                    TIMESTAMPTZ NOT NULL DEFAULT now()
);
