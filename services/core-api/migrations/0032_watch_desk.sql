-- Desk features on the watch (DECISIONS 45): the score history, the
-- recommendations sent to the notification area, and their grades against
-- what SOXL did afterwards. Nothing here touches an order.

CREATE TABLE IF NOT EXISTS watch_scores (
    id              BIGSERIAL PRIMARY KEY,
    as_of           TIMESTAMPTZ NOT NULL,
    direction       NUMERIC,
    risk_level      TEXT NOT NULL,
    mood            NUMERIC,
    stance          TEXT NOT NULL,
    payload         JSONB NOT NULL
);
CREATE INDEX IF NOT EXISTS watch_scores_as_of_idx ON watch_scores (as_of DESC);

CREATE TABLE IF NOT EXISTS watch_recommendations (
    id              BIGSERIAL PRIMARY KEY,
    dedupe_key      TEXT NOT NULL UNIQUE,
    source          TEXT NOT NULL,
    action          TEXT NOT NULL,
    horizon         TEXT NOT NULL,
    why             TEXT NOT NULL,
    evidence_for    JSONB NOT NULL DEFAULT '[]',
    evidence_against JSONB NOT NULL DEFAULT '[]',
    invalidation    JSONB NOT NULL DEFAULT '[]',
    issued_at       TIMESTAMPTZ NOT NULL,
    expires_at      TIMESTAMPTZ,
    soxl_price      NUMERIC NOT NULL,
    scores          JSONB,
    model           TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS watch_recommendations_issued_idx ON watch_recommendations (issued_at DESC);

-- One row per recommendation and horizon, written once.
CREATE TABLE IF NOT EXISTS watch_grades (
    rec_id          BIGINT NOT NULL REFERENCES watch_recommendations (id),
    horizon         TEXT NOT NULL,
    at              TIMESTAMPTZ NOT NULL,
    price           NUMERIC NOT NULL,
    return_pct      NUMERIC NOT NULL,
    hit             BOOLEAN,
    graded_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (rec_id, horizon)
);
