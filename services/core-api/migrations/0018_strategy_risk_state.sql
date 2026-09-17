-- #86: the kill switch's state must outlive the bot process.
--
-- bot-runtime tracked peak equity and the "halted" latch in memory only, so
-- every deploy, reschedule or version-watch restart reset both: after a 15%
-- drawdown halted a strategy, the restarted runner re-seeded its peak at the
-- lowered equity, cleared the halt and traded again -- the next halt needing a
-- fresh 15% from the bottom. The backtest measures drawdown from the peak of
-- the whole run, so the live kill switch was strictly looser than the one the
-- gate approved.
--
-- Keyed by (strategy_id, version): a newly activated version starts fresh,
-- exactly as its own backtest did. Restarting the SAME version resumes.
CREATE TABLE IF NOT EXISTS strategy_risk_state (
    strategy_id  TEXT        NOT NULL,
    version      INTEGER     NOT NULL,
    -- Highest account equity observed while this version ran. Only ever rises.
    peak_equity  NUMERIC,
    -- When a kill switch halted this version (bot clock, Unix ns), and why.
    -- Set once; a halted version stays halted until a new version is active.
    halted_at_ns BIGINT,
    halt_reason  TEXT,
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (strategy_id, version)
);
