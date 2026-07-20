-- Emergency controls: audit row per admin sweep (cancel-all / flatten-all /
-- panic). One row per call, written best-effort after the sweep.
CREATE TABLE IF NOT EXISTS admin_actions (
    id         BIGSERIAL PRIMARY KEY,
    action     TEXT NOT NULL,           -- cancel_all | flatten_all | panic
    username   TEXT NOT NULL,
    result     JSONB NOT NULL,          -- the {canceled,flattened,errors} summary
    ts_ns      BIGINT NOT NULL,         -- unix ns
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS admin_actions_created_at_idx ON admin_actions (created_at);
