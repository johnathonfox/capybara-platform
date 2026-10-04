-- bank-sync's own database (BANKING_DB, default `banking`). Nothing else
-- reads these tables: bank data never shares a database with anything an
-- agent or the service token can reach (DECISIONS 18).

-- One row per Plaid item (one bank login). The access token is stored only
-- sealed (AES-256-GCM, item id as associated data; see src/seal.rs).
CREATE TABLE IF NOT EXISTS items (
    item_id            TEXT PRIMARY KEY,
    institution_id     TEXT,
    institution_name   TEXT,
    token_sealed       BYTEA NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_synced_at     TIMESTAMPTZ,
    -- The last sync's failure, or Plaid's item.error (e.g.
    -- ITEM_LOGIN_REQUIRED). Both NULL when healthy.
    last_error_code    TEXT,
    last_error_message TEXT
);

-- Latest known state of each account. ON DELETE CASCADE so disconnecting an
-- item removes its accounts in the same statement (the legacy app 500'd on
-- exactly this FK; docs/legacy/LESSONS.md).
CREATE TABLE IF NOT EXISTS accounts (
    account_id    TEXT PRIMARY KEY,
    item_id       TEXT NOT NULL REFERENCES items(item_id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    official_name TEXT,
    mask          TEXT,
    plaid_type    TEXT NOT NULL,
    subtype       TEXT,
    asset_class   TEXT NOT NULL,
    current       NUMERIC,
    available     NUMERIC,
    credit_limit  NUMERIC,
    currency      TEXT,
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS accounts_item_idx ON accounts (item_id);

-- One row per UTC day: the totals as of that day's last sync. History for
-- the chart; recomputed from `accounts`, never edited by hand.
CREATE TABLE IF NOT EXISTS snapshots (
    day          DATE PRIMARY KEY,
    assets       NUMERIC NOT NULL,
    liabilities  NUMERIC NOT NULL,
    net_worth    NUMERIC NOT NULL,
    -- {class: signed decimal string}
    by_class     JSONB NOT NULL,
    taken_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
