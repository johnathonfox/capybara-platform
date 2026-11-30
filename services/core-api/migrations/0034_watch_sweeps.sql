-- The 30-minute sweep (DECISIONS 42/43/45): each run, what it read, what it
-- said, and what it cost. Its recommendations go to watch_recommendations
-- like the rules'. Nothing here touches an order.
CREATE TABLE IF NOT EXISTS watch_sweeps (
    id              BIGSERIAL PRIMARY KEY,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    state           TEXT NOT NULL,
    tier            TEXT NOT NULL,
    wake            TEXT NOT NULL,
    input           JSONB NOT NULL,
    lease_until     TIMESTAMPTZ,
    run_cap_usd     NUMERIC NOT NULL,
    cost_usd        NUMERIC NOT NULL DEFAULT 0,
    model           TEXT,
    output          JSONB,
    error           TEXT,
    recommendation_id BIGINT,
    finished_at     TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS watch_sweeps_created_idx ON watch_sweeps (created_at DESC);
