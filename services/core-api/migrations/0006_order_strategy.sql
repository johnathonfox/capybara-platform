-- Attribution: which strategy a bot order belongs to. NULL for manual human
-- orders. Additive; the submit path writes it at intent time. The leaderboard
-- joins oms_orders.order_id = order_submissions.client_order_id to aggregate
-- realized P&L per strategy.
ALTER TABLE order_submissions ADD COLUMN IF NOT EXISTS strategy_id TEXT;
CREATE INDEX IF NOT EXISTS order_submissions_strategy_id_idx
    ON order_submissions (strategy_id);
