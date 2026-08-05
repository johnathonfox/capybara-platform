-- R-BL9/R-BL10 follow-up: the protective order's idempotency key must be able
-- to CHANGE across attempts.
--
-- The key is derived from the entry's `client_order_id` so that the fill
-- trigger and the sweep, racing, land on one key and the broker dedups them.
-- But Alpaca enforces `client_order_id` uniqueness against the account's whole
-- order history, INCLUDING cancelled orders -- so a derived-once key is
-- single-use. Observed live 2026-08-04: after the exit cancelled a protective
-- stop and `clear_canceled_protection` re-armed the row, the sweep's
-- re-placement was refused as a duplicate, and the recovery path then resolved
-- the CANCELLED order and recorded it as live protection. The ledger read
-- "protected" while nothing rested at the broker.
--
-- The attempt number is what makes the key reusable without losing the
-- dedup: concurrent racers read the same attempt and derive the same key,
-- while a deliberate cancel increments it and frees a fresh one.
ALTER TABLE order_submissions
    ADD COLUMN IF NOT EXISTS protective_attempt INTEGER NOT NULL DEFAULT 0;
