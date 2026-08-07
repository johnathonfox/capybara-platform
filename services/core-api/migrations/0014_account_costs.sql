-- B5-BL9a: the fees that CANNOT be attributed to an instrument.
--
-- B5-BL9 corrected the in-kind crypto fee, because Alpaca names it: a CFEE row
-- carrying `symbol` and a signed `qty`. Two other real costs are not nameable
-- that way, and both are currently invisible to the leaderboard:
--
--   CFEE "Coin Pair Transaction Fee (USD)" -- the cash fee on a crypto SELL.
--     Carries net_amount and NO symbol at all. 34 of 81 CFEE rows on the
--     account are this leg (measured 2026-08-06).
--   FEE  (TAF / REG / CAT) -- regulatory pass-throughs on equities. Account
--     level, and routinely BATCHED across several trades, so even a timestamp
--     cannot pick out which one they belong to.
--
-- These are recorded at the ACCOUNT level and deliberately NOT allocated to a
-- strategy. That is the whole design decision, and it is a refusal rather than
-- an omission: any per-strategy split would be invented. Matching by nearest
-- timestamp is guessing, and pro-rating by volume assumes a relationship
-- between fee and volume that the batching makes false. This repo's standing
-- rule when an instrument cannot be resolved is to skip rather than guess
-- (see reconcile::activities), and the same rule applies to a strategy.
--
-- The consequence, stated plainly: per-strategy realized P&L remains slightly
-- OPTIMISTIC, by the share of these costs that strategy caused. Recording them
-- account-wide makes the size of that optimism visible instead of unknown,
-- which is the honest improvement available without inventing an allocation.
--
-- broker_activity_id is the PRIMARY KEY for the same reason it is on
-- position_adjustments: re-ingestion is a no-op by CONSTRAINT rather than by
-- care.
CREATE TABLE IF NOT EXISTS account_costs (
    broker_activity_id TEXT        PRIMARY KEY,
    -- 1 = crypto cash fee (CFEE, USD leg); 2 = equity regulatory fee (FEE).
    -- Discriminator values are persisted -- never renumber one.
    kind               SMALLINT    NOT NULL,
    -- Signed, in USD. Negative is a cost, which is how the broker reports it;
    -- the sign is preserved rather than abs()'d so a rebate could never be
    -- silently recorded as a charge.
    net_amount         NUMERIC     NOT NULL,
    -- The vendor's own prose (e.g. "TAF fee for proceed of 4 shares"). Kept
    -- because it is the ONLY thing tying an account-level fee back to what
    -- caused it, and discarding it would make a surprising charge
    -- uninvestigable.
    description        TEXT        NOT NULL DEFAULT '',
    ts_ns              BIGINT      NOT NULL,
    received_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS account_costs_ts_idx ON account_costs (ts_ns);
