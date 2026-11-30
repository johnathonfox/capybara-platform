-- The index watch (DECISIONS 44): phase 1 of 24-hour monitoring for the SOXL
-- desk's underlying stocks. Alerts only; nothing here touches an order.

-- Every price event index-watch detects, and every news item core-api's rule
-- reports. `dedupe_key` makes a repost a no-op.
CREATE TABLE IF NOT EXISTS watch_events (
    id              BIGSERIAL PRIMARY KEY,
    dedupe_key      TEXT NOT NULL UNIQUE,
    kind            TEXT NOT NULL,
    symbol          TEXT NOT NULL,
    severity        TEXT NOT NULL,
    title           TEXT NOT NULL,
    detail          TEXT NOT NULL,
    url             TEXT,
    observed_at     TIMESTAMPTZ NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    notify          BOOLEAN NOT NULL,
    news_id         BIGINT
);
CREATE INDEX IF NOT EXISTS watch_events_symbol_idx ON watch_events (symbol, id DESC);
CREATE INDEX IF NOT EXISTS watch_events_notify_idx ON watch_events (id) WHERE notify;

-- Polled news, deduplicated, and the triage worker's queue. Headline and
-- summary are untrusted vendor text, cleaned and capped before they arrive.
CREATE TABLE IF NOT EXISTS watch_news (
    id              BIGSERIAL PRIMARY KEY,
    dedupe_key      TEXT NOT NULL UNIQUE,
    published_at    TIMESTAMPTZ NOT NULL,
    publisher       TEXT,
    headline        TEXT NOT NULL,
    summary         TEXT,
    url             TEXT,
    symbols         TEXT[] NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    triage_state    TEXT NOT NULL,
    claimed_at      TIMESTAMPTZ,
    lease_until     TIMESTAMPTZ,
    run_cap_usd     NUMERIC,
    cost_usd        NUMERIC NOT NULL DEFAULT 0,
    model           TEXT,
    sentiment       TEXT,
    impact          TEXT,
    note            TEXT,
    triage_error    TEXT,
    triaged_at      TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS watch_news_published_idx ON watch_news (published_at DESC);
CREATE INDEX IF NOT EXISTS watch_news_pending_idx ON watch_news (created_at) WHERE triage_state = 'pending';

-- The board of trends: one row, replaced on every watch tick, with the
-- watch's own heartbeat beside it.
CREATE TABLE IF NOT EXISTS watch_board (
    singleton       BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    board           JSONB NOT NULL,
    heartbeat       JSONB NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
