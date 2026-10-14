-- BACKLOG F-25: a stored print keeps its sale conditions, and what they let
-- it move on a minute bar, so a correction re-derives a bar by the same rules
-- the aggregator built it with (marketdata::eligibility, Alpaca's own minute
-- rules).
--
-- All nullable, no default: an in-place add on a compressed hypertable (as in
-- 0004). NULL is a row written before this migration, when the aggregator
-- folded every print into every field; readers treat a NULL flag as TRUE, so
-- those bars re-derive exactly as they were built.

-- Alpaca's `c` and `z`, verbatim. Empty array / empty tape on crypto.
ALTER TABLE md_trades ADD COLUMN conditions text[];
ALTER TABLE md_trades ADD COLUMN tape text;

-- Whether this print may move a minute bar's open, high, low and close.
ALTER TABLE md_trades ADD COLUMN bar_price boolean;
-- Whether it adds to a minute bar's volume and trade count. A bar's
-- `emitted_trade_count` counts exactly these prints.
ALTER TABLE md_trades ADD COLUMN bar_volume boolean;
