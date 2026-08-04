-- R-BL5 decision 3: a strategy VERSION HANDOVER, modelled as a real transfer
-- rather than as an exception in the money math.
--
-- The decided rule is transfer at fair value: on handover the position marks to
-- market, the old version books its P&L up to that mark, and the new version
-- measures its own delta from there. Plain FIFO does the opposite -- realized
-- P&L accrues to whoever OPENED the lot, so the entire gain would land on the
-- old version when the new one eventually closes.
--
-- Resolution: a handover expands, at REPLAY time, into a synthetic pair of
-- fills at `mark_px` -- one consuming the old version's lots, one opening
-- equivalent lots for the new version. `fifo`'s rule is then untouched: no
-- special case, no second code path to keep in step, and the number is
-- deterministic and replayable forever, which is the property the whole engine
-- rests on. Partial exits afterwards need no extra rule either, because the
-- position re-based wholesale.
--
-- `qty` is SIGNED: positive long, negative short. Money is numeric, never a
-- float (principle #4).
CREATE TABLE IF NOT EXISTS strategy_handovers (
    handover_id   BIGSERIAL   PRIMARY KEY,
    instrument_id TEXT        NOT NULL,
    from_id       TEXT        NOT NULL,
    from_version  INT,
    to_id         TEXT        NOT NULL,
    to_version    INT         NOT NULL,
    qty           NUMERIC     NOT NULL,
    mark_px       NUMERIC     NOT NULL,
    ts_ns         BIGINT      NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- Replay reads every row in (ts_ns, handover_id) order to merge them into the
-- fill stream, so that is the index.
CREATE INDEX IF NOT EXISTS strategy_handovers_ts_idx
    ON strategy_handovers (ts_ns, handover_id);

-- What the PREVIOUS process actually booted with. Deliberately NOT the same
-- thing as `strategy_active_versions`, which is administrative INTENT -- the
-- gap between intent and what is running is the entire point of this table.
--
-- THE TRAP IT EXISTS FOR: restart is not handover. Pod evictions, crashes and
-- ordinary deploys all restart the process. Emitting a handover on "process
-- started" would re-base the position on every one of them and inflate the old
-- version's attributed P&L without bound -- silently, because nothing about the
-- resulting number looks wrong. The event fires only when the version actually
-- differs from what the previous process booted with, which requires PERSISTING
-- the booted version rather than inferring it from anything observable at boot.
--
-- No foreign key into `strategies`: this records what a process observed, and
-- it must stay readable even if the strategy row is later removed -- the same
-- reasoning as `strategy_activation_events`.
CREATE TABLE IF NOT EXISTS strategy_running_versions (
    id          TEXT        PRIMARY KEY,
    version     INT         NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
