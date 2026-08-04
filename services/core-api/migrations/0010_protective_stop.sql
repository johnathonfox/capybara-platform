-- R-BL9: a protective stop that core-api places AFTER the entry fills.
--
-- Alpaca will not attach a bracket to a crypto order at all
-- ("crypto orders not allowed for advanced order_class: otoco"), and refuses a
-- plain `stop` for crypto ("invalid order type for crypto order"). The only
-- broker-held crypto stop is a standalone `stop_limit` placed once the position
-- exists. Measured against paper 2026-08-04; see
-- docs/verification/2026-08-04-r-bl8-bot-emitted-order.md.
--
-- So the entry carries its intended stop LEVEL as metadata rather than as an
-- order leg, and core-api places the real order when the fill arrives. These
-- two columns are what make that recoverable rather than a promise held in one
-- process's memory -- which is the whole point: an in-memory stop is exactly
-- what principle #6 forbids.
--
-- `protective_stop_px` -- the level the strategy asked for. NULL means this
--   submission wants no post-fill protection (every manual order, and every
--   equity bot entry, which carries a real attached bracket instead).
-- `protective_order_id` -- the broker order id once placed. NULL alongside a
--   non-NULL stop price means "wanted, not yet placed", which is exactly the
--   query the unprotected-position sweep runs.
ALTER TABLE order_submissions
    ADD COLUMN IF NOT EXISTS protective_stop_px  NUMERIC,
    ADD COLUMN IF NOT EXISTS protective_order_id TEXT;

-- The sweep's query: wanted but not yet placed. Partial, because the
-- overwhelming majority of rows want no protection and should not be indexed.
CREATE INDEX IF NOT EXISTS order_submissions_unprotected_idx
    ON order_submissions (client_order_id)
    WHERE protective_stop_px IS NOT NULL AND protective_order_id IS NULL;
