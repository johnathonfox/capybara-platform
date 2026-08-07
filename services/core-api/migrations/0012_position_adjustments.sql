-- B5-BL9: our ledger diverges from broker truth on every fee-shaved crypto
-- fill, and the difference never clears.
--
-- Alpaca charges the crypto taker fee IN KIND on the buy: the order reports one
-- filled_qty and a smaller quantity actually becomes available. Measured
-- against paper 2026-08-06 -- buy 0.0002 / sell 0.0001995, buy 0.000306621 /
-- sell 0.000305854, buy 0.0005 / sell 0.00049875: exactly 0.25%, every time.
-- Both legs land in oms_orders at their broker-reported filled_qty, so a
-- complete round trip leaves +0.0000005 behind permanently. net_position is
-- derived from those rows, and it feeds order sizing, the panic sweep and the
-- risk gate.
--
-- The correction is NOT inferred. Alpaca emits it as a first-class CFEE
-- activity carrying the signed in-kind quantity, the fill price, the (slashless)
-- symbol and a stable id. So fee dust is identified BY NAME, not by magnitude
-- -- there is no tolerance gate, and therefore nothing can hide under one.
-- Whatever still diverges after every CFEE row is applied is a genuine
-- ledger-vs-broker disagreement, which is the case worth being loud about.
--
-- broker_activity_id is the PRIMARY KEY on purpose. Alpaca activity ids are
-- stable across pagination and re-reads, so re-ingestion is a no-op by
-- CONSTRAINT rather than by care. This repo has shipped idempotency that
-- depended on care and it has not gone well.
--
-- kind is a discriminator from the start so a later adjustment source (a manual
-- correction, another venue's fee model) is distinguishable without a migration.
CREATE TABLE IF NOT EXISTS position_adjustments (
    broker_activity_id TEXT        PRIMARY KEY,
    instrument_id      TEXT        NOT NULL,
    qty_delta          NUMERIC     NOT NULL,
    price              NUMERIC     NOT NULL,
    kind               SMALLINT    NOT NULL,
    ts_ns              BIGINT      NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS position_adjustments_instrument_idx
    ON position_adjustments (instrument_id);
