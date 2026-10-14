-- Gap #11: GET /orders/submissions lists the rows whose fate is unknown
-- (pending) or recently failed, newest first. Partial, so it stays small:
-- almost every row is submitted or rejected. Additive only.
CREATE INDEX IF NOT EXISTS order_submissions_unsettled_idx
    ON order_submissions (updated_at)
    WHERE status IN ('pending', 'failed');
