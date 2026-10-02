-- Trade ideas (PLAN B2, DECISIONS 21): candidates from the post-close scan or
-- an operator's "Analyze symbol", the context gathered for each, the agent
-- runs that analyzed them, and core-api's own gate verdict. Money is NUMERIC
-- in columns and decimal STRINGS inside jsonb, as everywhere else.
--
-- core-api is the only writer: idea-scout and agent-runner write through its
-- HTTP routes with the service token. The status column is TEXT so a row reads
-- plainly in psql; `ideas::state` is the only code that decides transitions.

CREATE TABLE IF NOT EXISTS trade_ideas (
    id             TEXT        PRIMARY KEY,
    symbol         TEXT        NOT NULL,
    origin         TEXT        NOT NULL CHECK (origin IN ('scan', 'adhoc')),
    scan_date      DATE,
    direction_hint TEXT        CHECK (direction_hint IN ('long', 'short')),
    rank_score     NUMERIC,
    rank_facts     JSONB,
    status         TEXT        NOT NULL DEFAULT 'pending' CHECK (status IN (
                       'pending', 'gathering', 'ready', 'analyzing', 'analyzed',
                       'rejected', 'failed', 'loaded', 'submitted', 'expired',
                       'dismissed')),
    status_reason  TEXT,
    attempts       SMALLINT    NOT NULL DEFAULT 0,
    lease_until    TIMESTAMPTZ,
    -- Result. Written only from core-api's own gate verdict on /result.
    direction      TEXT        CHECK (direction IN ('long', 'short')),
    rating         TEXT,
    entry_px       NUMERIC,
    stop_px        NUMERIC,
    target_px      NUMERIC,
    reference_px   NUMERIC,
    idea           JSONB,
    gate           JSONB,
    expires_at     TIMESTAMPTZ NOT NULL,
    requested_by   TEXT,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    loaded_at      TIMESTAMPTZ,
    submitted_at   TIMESTAMPTZ,
    decided_at     TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS trade_ideas_status_idx ON trade_ideas (status, created_at);
CREATE INDEX IF NOT EXISTS trade_ideas_symbol_idx ON trade_ideas (symbol, updated_at);
-- At most one OPEN idea per symbol: a second scan or a double-clicked
-- Analyze returns the existing row instead of paying for a second committee.
CREATE UNIQUE INDEX IF NOT EXISTS trade_ideas_one_open_per_symbol
    ON trade_ideas (symbol)
    WHERE status IN ('pending', 'gathering', 'ready', 'analyzing', 'analyzed', 'loaded');

-- Context snapshots, append-only; the latest per idea is the one used. The
-- facts the gate needs are typed columns, never fished out of the payload.
CREATE TABLE IF NOT EXISTS trade_idea_contexts (
    context_id       BIGSERIAL   PRIMARY KEY,
    idea_id          TEXT        NOT NULL REFERENCES trade_ideas (id),
    gathered_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    as_of_session    DATE        NOT NULL,
    reference_px     NUMERIC,
    shortable        BOOLEAN,
    atr14            NUMERIC,
    earnings_in_days INT,
    payload          JSONB       NOT NULL,
    source_status    JSONB       NOT NULL,
    payload_sha256   TEXT        NOT NULL
);
CREATE INDEX IF NOT EXISTS trade_idea_contexts_idea_idx
    ON trade_idea_contexts (idea_id, context_id DESC);

-- Macro once per session, shared by every idea that day.
CREATE TABLE IF NOT EXISTS macro_snapshots (
    session_date  DATE        PRIMARY KEY,
    payload       JSONB       NOT NULL,
    source_status JSONB       NOT NULL,
    gathered_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per agent attempt. Also the cost ledger the DAILY cap reads.
CREATE TABLE IF NOT EXISTS idea_runs (
    run_id      BIGSERIAL   PRIMARY KEY,
    idea_id     TEXT        NOT NULL REFERENCES trade_ideas (id),
    context_id  BIGINT      REFERENCES trade_idea_contexts (context_id),
    started_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    outcome     TEXT        CHECK (outcome IN ('analyzed', 'rejected', 'failed', 'budget', 'lapsed')),
    cost_usd    NUMERIC     NOT NULL DEFAULT 0 CHECK (cost_usd >= 0),
    tokens_in   BIGINT,
    tokens_out  BIGINT,
    models      JSONB,
    transcript  JSONB,
    runner_gate JSONB,
    error       TEXT
);
CREATE INDEX IF NOT EXISTS idea_runs_started_idx ON idea_runs (started_at);
CREATE INDEX IF NOT EXISTS idea_runs_idea_idx ON idea_runs (idea_id);

-- One row per post-close scan: how many candidates, and why the rest dropped.
CREATE TABLE IF NOT EXISTS idea_scans (
    session_date DATE        PRIMARY KEY,
    started_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at  TIMESTAMPTZ,
    universe     INT,
    ranked       INT,
    inserted     INT         NOT NULL DEFAULT 0,
    dropped      JSONB       NOT NULL DEFAULT '{}'::jsonb
);
