-- Admin settings (DECISIONS 26; operator request 2026-10-24: "an admin toggle
-- to turn off the daily analysis of the scanner/ideas"): operational switches
-- an admin flips in the web UI, and every change to them. The first is
-- `idea_daily_scan` (`on` or `paused`), which pauses idea-scout's daily scan
-- and the committee's grading of the ideas it posts.
--
-- A setting may only narrow what env and the overlay values arm, or choose
-- among options they arm; it never arms anything, and none sits in an order
-- path. A missing row means the setting's default.
--
-- The SQL checks no list of keys or values: the allow-list is Rust's
-- `contracts::admin_settings::KNOWN`, so a new setting needs no constraint
-- change. Every change is one transaction in core-api (`settings::db`): the
-- upsert and its history row, where `value_old` is the value in force before
-- (the default while there was no row). Setting the value already in force
-- records nothing. Not `admin_actions`: that is the emergency-sweep log.
CREATE TABLE IF NOT EXISTS admin_settings (
    key        TEXT PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_]{0,62}$'),
    value      TEXT NOT NULL CHECK (length(value) BETWEEN 1 AND 64),
    updated_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS admin_setting_history (
    id         BIGSERIAL PRIMARY KEY,
    key        TEXT NOT NULL,
    value_old  TEXT NOT NULL,
    value_new  TEXT NOT NULL,
    changed_by TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS admin_setting_history_key_idx
    ON admin_setting_history (key, id DESC);
