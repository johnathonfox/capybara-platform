-- "Ask the analyst" for a bracket's levels (DECISIONS 24): the operator asks
-- on the ticket, agent-runner's levels worker answers with one model call,
-- and core-api checks the answer before the ticket offers it. Each row is one
-- ask and also the ledger the daily cap reads: a claimed ask is held against
-- the cap at its own `run_cap_usd` until it reports.
CREATE TABLE IF NOT EXISTS levels_asks (
    id            TEXT        PRIMARY KEY,               -- la_<32 hex>
    instrument_id TEXT        NOT NULL,
    side          TEXT        NOT NULL CHECK (side IN ('buy', 'sell')),
    entry         NUMERIC     NOT NULL CHECK (entry > 0),
    from_quote    BOOLEAN     NOT NULL,
    -- core-api's own facts for the analyst (contracts::levels_ask::AnalystContext).
    context       JSONB       NOT NULL,
    status        TEXT        NOT NULL DEFAULT 'queued' CHECK (status IN
                    ('queued', 'claimed', 'done', 'failed', 'expired')),
    created_by    TEXT        NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    claimed_at    TIMESTAMPTZ,
    lease_until   TIMESTAMPTZ,
    run_cap_usd   NUMERIC     CHECK (run_cap_usd > 0),
    cost_usd      NUMERIC     NOT NULL DEFAULT 0 CHECK (cost_usd >= 0),
    -- A lapsed claim is counted at its cap: what it spent was never reported.
    cost_estimated BOOLEAN    NOT NULL DEFAULT false,
    tokens_in     BIGINT,
    tokens_out    BIGINT,
    model         TEXT,
    -- The analyst's proposal, and core-api's check of it.
    proposal      JSONB,
    check_result  JSONB,
    error         TEXT,
    finished_at   TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS levels_asks_status_idx ON levels_asks (status, created_at);
CREATE INDEX IF NOT EXISTS levels_asks_created_idx ON levels_asks (created_at);
