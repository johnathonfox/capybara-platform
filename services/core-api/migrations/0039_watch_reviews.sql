-- A frontier model's take on a page (W3, operator 2026-12-03: "Review on
-- page alerts"). core-api freezes the snapshot when a page is new; agent-
-- runner's review worker writes the take; telegram-bot sends it. At most
-- two attempts per page, one at a time, a daily count and a daily spend of
-- their own within the desk's cap. Never graded, never a recommendation.
CREATE TABLE IF NOT EXISTS watch_reviews (
    id              BIGSERIAL PRIMARY KEY,
    event_id        BIGINT NOT NULL REFERENCES watch_events (id) ON DELETE CASCADE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    state           TEXT NOT NULL,
    input           JSONB NOT NULL,
    lease_until     TIMESTAMPTZ,
    run_cap_usd     NUMERIC NOT NULL,
    cost_usd        NUMERIC NOT NULL DEFAULT 0,
    model           TEXT,
    output          JSONB,
    error           TEXT,
    finished_at     TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS watch_reviews_event_idx ON watch_reviews (event_id);
CREATE UNIQUE INDEX IF NOT EXISTS watch_reviews_one_done_idx ON watch_reviews (event_id) WHERE state = 'done';
