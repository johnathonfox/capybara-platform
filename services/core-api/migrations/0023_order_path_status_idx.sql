-- Gap #45: GET /system/order-path reads the newest stream and reconcile
-- event times and the newest submitted order on every poll. Without these,
-- both were full scans of append-only tables. Additive.
CREATE INDEX IF NOT EXISTS oms_order_events_processed_at_idx
    ON oms_order_events (processed_at);
CREATE INDEX IF NOT EXISTS order_submissions_submitted_ts_idx
    ON order_submissions (ts_submitted) WHERE status = 'submitted';
