-- R-BL6: a strategy can be `approved` + `active` in the registry with NOTHING
-- RUNNING, and today nothing anywhere notices. That silence is the defect --
-- writing the Deployment YAML by hand is merely inconvenient.
--
-- core-api has no Kubernetes API access by design, so it can only know what
-- bot-runtime tells it. Catching a DIED pod (not just a never-deployed one) is
-- what forces a periodic liveness heartbeat rather than a one-shot registration.
--
-- The heartbeat must be emitted whether the strategy is ACTIVE OR IDLE. Idle
-- pods stay up (R-BL6 decision, 2026-08-05), so without a beat from an idle pod
-- "no row" would mean both "never deployed" and "deployed and correctly
-- dormant" -- exactly the ambiguity this table exists to remove.
-- `running_version IS NULL` is the idle case, and it is a HEALTHY state.
--
-- Deliberately NOT folded into the running-version report:
-- `report_running_version` fires once per version change and carries position
-- marks so P&L attribution is right (R-BL5 slice 4). Making it periodic would
-- re-stamp those marks on every beat and corrupt the attribution it exists to
-- protect. This write is cheap and mark-free.
--
-- One row per strategy, upserted: we care about liveness now, not history. A
-- beat log would grow without bound for a signal whose only question is "how
-- old is the newest one".
CREATE TABLE IF NOT EXISTS strategy_heartbeats (
    strategy_id     TEXT        PRIMARY KEY,
    -- The version this process is RUNNING. NULL means idle: the pod is alive
    -- and correctly running nothing, because no version is active.
    running_version INTEGER,
    -- Bot-side clock, Unix nanoseconds, kept for the wire record.
    ts_ns           BIGINT      NOT NULL,
    -- SERVER-side receipt time, which is what staleness is measured against.
    -- Trusting the bot's own clock would let a pod with a skewed or frozen
    -- clock report itself perpetually fresh -- a dead pod that looks alive is
    -- the exact failure this alarm exists to catch.
    received_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
