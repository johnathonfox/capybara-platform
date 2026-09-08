-- F-14a: lifetime funding, so "all-time P&L" can be computed at all.
--
-- The account panel's period figure uses Alpaca's `base_value`, which is the
-- equity at the START OF THE REQUESTED PERIOD, not the account's lifetime
-- funding. Subtracting it answers "up since March", never "up since inception".
-- The `JNLC` activity is the deposit/withdrawal row, and until now nothing in
-- the platform touched it.
--
-- Measured on this paper account 2026-09-08: exactly one row,
-- `net_amount = "30000"`, `date = 2026-03-26`, `created_at` the following
-- morning. That single row is the entire funding history, which is why the
-- ingest deliberately does NOT use the reconcile lookback -- see
-- `reconcile::sweep::ingest_funding`. A 24h window (the default) would have
-- reported lifetime funding as zero, forever, and an all-time P&L computed
-- against zero funding would read as the entire account balance being profit.
--
-- broker_activity_id is the PRIMARY KEY for the same reason it is on
-- `position_adjustments` and `account_costs`: re-ingestion is a no-op by
-- CONSTRAINT rather than by care. This table is re-walked from account
-- inception on every sweep, so that property is load-bearing here, not merely
-- tidy.
CREATE TABLE IF NOT EXISTS account_funding (
    broker_activity_id TEXT        PRIMARY KEY,
    -- Signed, in USD. A deposit is positive and a withdrawal negative, exactly
    -- as the broker reports it; the sign is preserved rather than abs()'d so a
    -- withdrawal can never be recorded as funding added.
    net_amount         NUMERIC     NOT NULL,
    -- The vendor's own prose. Empty on this account's only row, kept because
    -- it is the only thing that could distinguish two same-day transfers.
    description        TEXT        NOT NULL DEFAULT '',
    ts_ns              BIGINT      NOT NULL,
    received_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS account_funding_ts_idx ON account_funding (ts_ns);
