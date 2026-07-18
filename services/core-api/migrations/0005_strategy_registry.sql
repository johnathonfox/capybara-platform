-- Strategy registry (Slice M): a persisted, versioned strategy spec store
-- plus an append-only promotion-report log. `strategies` PK is (id, version)
-- — a re-register bumps the version rather than overwriting. `status`:
-- 0=candidate, 1=approved, 2=rejected, 3=retired. `spec`/`report` are jsonb
-- transport only — every numeric value inside them is a decimal STRING
-- (never a JSON number), matching the spec's own strict typed contract and
-- the platform's "money is never a float" rule.

CREATE TABLE IF NOT EXISTS strategies (
    id         TEXT        NOT NULL,
    version    INT         NOT NULL,
    spec       JSONB       NOT NULL,
    status     SMALLINT    NOT NULL DEFAULT 0 CHECK (status BETWEEN 0 AND 3),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (id, version)
);
CREATE INDEX IF NOT EXISTS strategies_status_idx ON strategies (status);

-- Append-only promotion-report log: one row per promotion attempt against a
-- specific (id, version); never updated in place (mirrors `oms_order_events`'s
-- append-only audit pattern). `verdict`: 0=Pass, 1=Fail. `promotion_id` is a
-- surrogate PK (distinct from the strategy's own text `id` column).
CREATE TABLE IF NOT EXISTS strategy_promotions (
    promotion_id BIGSERIAL   PRIMARY KEY,
    id           TEXT        NOT NULL,
    version      INT         NOT NULL,
    report       JSONB       NOT NULL,
    verdict      SMALLINT    NOT NULL CHECK (verdict IN (0, 1)),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (id, version) REFERENCES strategies (id, version)
);
CREATE INDEX IF NOT EXISTS strategy_promotions_id_version_idx
    ON strategy_promotions (id, version);
