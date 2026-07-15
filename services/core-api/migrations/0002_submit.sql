-- Write-ahead intent ledger: what we ASKED the broker to do. Distinct from
-- oms_orders (broker TRUTH, fed by the A->B stream). The PK is the dedup point
-- BEFORE the vendor call — a duplicate client_order_id never re-submits.
CREATE TABLE IF NOT EXISTS order_submissions (
    client_order_id TEXT PRIMARY KEY,
    instrument_id   TEXT        NOT NULL,
    side            SMALLINT    NOT NULL,
    request         JSONB       NOT NULL,
    broker_order_id TEXT,
    status          TEXT        NOT NULL,  -- pending | submitted | rejected | failed
    http_status     SMALLINT,
    ts_submitted    BIGINT      NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Durable audit of risk rejections (also fanned out on oms.rejections.v1).
CREATE TABLE IF NOT EXISTS order_rejections (
    id              BIGSERIAL   PRIMARY KEY,
    client_order_id TEXT        NOT NULL,
    instrument_id   TEXT        NOT NULL,
    request         JSONB       NOT NULL,
    codes           TEXT[]      NOT NULL,
    messages        JSONB       NOT NULL,
    ts_ns           BIGINT      NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
