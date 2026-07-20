-- OMS order state (sub-project B). Money is NUMERIC (never float). Two tables:
-- the authoritative current-state projection, and an append-only idempotency
-- ledger that is also the audit trail of every processed broker event.

CREATE TABLE oms_orders (
    order_id        text        PRIMARY KEY,
    broker_order_id text        NOT NULL DEFAULT '',
    instrument_id   text        NOT NULL DEFAULT '',
    side            smallint    NOT NULL,
    status          smallint    NOT NULL,
    origin          smallint    NOT NULL,
    qty             numeric     NOT NULL DEFAULT 0,
    filled_qty      numeric     NOT NULL DEFAULT 0,
    avg_fill_px     numeric,
    limit_px        numeric,
    reason          text        NOT NULL DEFAULT '',
    ts_ns           bigint      NOT NULL,
    updated_at      timestamptz NOT NULL DEFAULT now()
);

-- One row per processed broker event. The PK dedups at-least-once redelivery
-- (INSERT ... ON CONFLICT DO NOTHING); the raw event + ts is the audit trail and
-- the durable record a reconcile/outbox relay (sub-project E) can replay from.
CREATE TABLE oms_order_events (
    idempotency_key text        PRIMARY KEY,
    order_id        text        NOT NULL,
    event           text        NOT NULL,
    ts_ns           bigint      NOT NULL,
    processed_at    timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX oms_order_events_order_id_idx ON oms_order_events (order_id);
