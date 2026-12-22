-- One row per scheduled-factory run of a brief (contracts::factory_run), so a
-- strategy version can be traced to the prompts and models that wrote it.
-- Until now the run's fingerprint was computed and dropped. No foreign key to
-- `strategies`: a run may register nothing, and a version may be cleaned up.
CREATE TABLE IF NOT EXISTS factory_runs (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    strategy_id   TEXT        NOT NULL,
    instrument_id TEXT        NOT NULL,
    objective     TEXT        NOT NULL,
    started_at_ns  BIGINT     NOT NULL,
    finished_at_ns BIGINT     NOT NULL,
    outcome       TEXT        NOT NULL
        CHECK (outcome IN ('approved', 'rejected', 'dry_run', 'error', 'no_bars')),
    version       INTEGER,
    error         TEXT,
    cost_usd      NUMERIC     NOT NULL CHECK (cost_usd >= 0),
    calls         INTEGER     NOT NULL CHECK (calls >= 0),
    fingerprint   JSONB,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A report repeated after a lost answer is the same run.
    UNIQUE (strategy_id, started_at_ns)
);
