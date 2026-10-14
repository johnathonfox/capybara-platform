-- Strategy briefs (DECISIONS 22): an admin asks for a strategy, agent-runner's
-- brief worker authors a spec for it on demand, and core-api's own promotion
-- gate decides. This table is the request and its lifecycle; it never holds
-- a verdict. Reads join the registry (`strategies.status`, the newest
-- `strategy_promotions` row) so the answer shown is always core-api's own.
CREATE TABLE IF NOT EXISTS strategy_briefs (
    id                 TEXT        PRIMARY KEY,               -- brief_<32 hex>
    instrument_id      TEXT        NOT NULL,                  -- registry ids only
    -- Backstop only: the application limit is BRIEF_OBJECTIVE_MAX_CHARS.
    objective          TEXT        NOT NULL CHECK (char_length(objective) BETWEEN 1 AND 4000),
    long_only          BOOLEAN     NOT NULL,
    long_only_reason   TEXT        NOT NULL CHECK (long_only_reason IN ('operator', 'crypto', 'not_shortable')),
    -- 3..51: strategy-controller deploys `bot-runtime-<id>` as a DNS label.
    strategy_id        TEXT        NOT NULL CHECK (strategy_id ~ '^[a-z0-9][a-z0-9-]{1,49}[a-z0-9]$'),
    strategy_id_source TEXT        NOT NULL CHECK (strategy_id_source IN ('derived', 'operator')),
    status             TEXT        NOT NULL DEFAULT 'queued' CHECK (status IN
                         ('queued', 'authoring', 'done', 'failed', 'cancelled', 'expired')),
    status_reason      TEXT,
    attempts           SMALLINT    NOT NULL DEFAULT 0,
    lease_until        TIMESTAMPTZ,
    current_run_id     BIGINT,
    expires_at         TIMESTAMPTZ NOT NULL,
    created_by         TEXT        NOT NULL,
    cancelled_by       TEXT,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at        TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS strategy_briefs_status_idx ON strategy_briefs (status, created_at);
CREATE INDEX IF NOT EXISTS strategy_briefs_created_idx ON strategy_briefs (created_at);
-- A repeated request for an open lineage returns the open brief instead of
-- paying for a second authoring run.
CREATE UNIQUE INDEX IF NOT EXISTS strategy_briefs_one_open_per_lineage
    ON strategy_briefs (strategy_id) WHERE status IN ('queued', 'authoring');

-- One row per authoring attempt: also the ledger the daily cap reads. A run
-- still in flight is held against the cap at its own `run_cap_usd`.
CREATE TABLE IF NOT EXISTS strategy_brief_runs (
    run_id           BIGSERIAL   PRIMARY KEY,
    brief_id         TEXT        NOT NULL REFERENCES strategy_briefs (id),
    started_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at      TIMESTAMPTZ,
    outcome          TEXT        CHECK (outcome IN
                       ('approved', 'rejected', 'unpromoted', 'failed', 'budget', 'lapsed')),
    run_cap_usd      NUMERIC     NOT NULL CHECK (run_cap_usd > 0),
    cost_usd         NUMERIC     NOT NULL DEFAULT 0 CHECK (cost_usd >= 0),
    -- A lapsed run is counted at its cap until (if ever) it reports.
    cost_estimated   BOOLEAN     NOT NULL DEFAULT false,
    tokens_in        BIGINT,
    tokens_out       BIGINT,
    models           JSONB,
    transcript       JSONB,
    strategy_id      TEXT,
    strategy_version INT,
    registered_at    TIMESTAMPTZ,
    -- The worker's own advisory reading; never shown as the verdict.
    runner_verdict   TEXT        CHECK (runner_verdict IN ('pass', 'fail')),
    -- e.g. 'short_side_on_long_only': the spec contradicts the brief.
    brief_check      TEXT,
    error            TEXT,
    error_class      TEXT,
    FOREIGN KEY (strategy_id, strategy_version) REFERENCES strategies (id, version)
);
CREATE INDEX IF NOT EXISTS strategy_brief_runs_started_idx ON strategy_brief_runs (started_at);
CREATE INDEX IF NOT EXISTS strategy_brief_runs_brief_idx ON strategy_brief_runs (brief_id, run_id DESC);
CREATE UNIQUE INDEX IF NOT EXISTS strategy_brief_runs_one_run_per_version
    ON strategy_brief_runs (strategy_id, strategy_version) WHERE strategy_version IS NOT NULL;
