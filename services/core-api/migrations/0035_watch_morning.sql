-- The daily brief (DECISIONS 45, W6): one a Pacific day before the open, a
-- report on what the watch already said. Up to three attempts a day; the
-- first done one is the day's brief. Its spend counts against the desk's
-- daily cap with triage and the sweep.
CREATE TABLE IF NOT EXISTS watch_morning (
    id              BIGSERIAL PRIMARY KEY,
    day             DATE NOT NULL,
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
CREATE INDEX IF NOT EXISTS watch_morning_day_idx ON watch_morning (day DESC, id DESC);
CREATE UNIQUE INDEX IF NOT EXISTS watch_morning_one_done_idx ON watch_morning (day) WHERE state = 'done';
