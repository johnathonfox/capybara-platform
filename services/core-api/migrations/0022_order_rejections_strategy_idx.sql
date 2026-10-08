-- Gap #10: GET /orders/rejections?strategy_id= reads one strategy's risk
-- rejections, newest first. The strategy is the request echo's own field
-- (`RequestEcho.strategy_id`, written with every rejection), so the index is
-- on that expression, ordered like the read. Additive; the table is small.
CREATE INDEX IF NOT EXISTS order_rejections_strategy_idx
    ON order_rejections ((request->>'strategy_id'), id DESC);
