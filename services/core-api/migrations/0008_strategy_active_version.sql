-- R-BL5: which version of a strategy is live.
--
-- Selection lives in the DATABASE, set administratively -- not in a values
-- file. CLAUDE.md #7 ("live is a values-file promotion, never a code branch")
-- governs paper->live ENVIRONMENT promotion and does not reach strategy
-- selection. The registry is already keyed (id, version), so the active pointer
-- belongs beside what it points at, and it buys a real DEACTIVATE, which does
-- not otherwise exist for bots at all -- today the only stop is scaling a
-- deployment to zero.
--
-- At most one row per strategy: a strategy runs one version, or none.
-- Deactivate DELETEs the row. The FK guarantees the pointer can only name a
-- version that exists; core-api additionally refuses to activate a version that
-- is not `approved`, or activation becomes a way around the promotion gauntlet
-- R-BL4 exists to enforce.
--
-- NOTE the guard asymmetry this table creates, which is the security core of
-- R-BL5: writes here are gated on `require_admin`, NOT on the registry's own
-- `may_write` -- that admits ROLE_SERVICE, and `agent-runner` holds that token.
-- A values file could not be written by agent-runner; a registry row can.
CREATE TABLE IF NOT EXISTS strategy_active_versions (
    id           TEXT        PRIMARY KEY,
    version      INT         NOT NULL,
    activated_by TEXT        NOT NULL,
    activated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (id, version) REFERENCES strategies (id, version)
);

-- Append-only audit of every activation and deactivation, mirroring
-- `strategy_promotions` / `oms_order_events`. The pointer table above holds
-- only current state and loses its history on the next flip; "who turned this
-- on, and when" is a question an operator will ask about a bot that traded.
-- `version` NULL means deactivated.
CREATE TABLE IF NOT EXISTS strategy_activation_events (
    event_id   BIGSERIAL   PRIMARY KEY,
    id         TEXT        NOT NULL,
    version    INT,
    actor      TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS strategy_activation_events_id_idx
    ON strategy_activation_events (id, event_id DESC);
