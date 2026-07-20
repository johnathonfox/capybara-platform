-- Slice F: auth. users + server-side opaque sessions. No money columns.
CREATE TABLE IF NOT EXISTS users (
    username      TEXT PRIMARY KEY,
    password_hash TEXT    NOT NULL,          -- argon2 PHC string
    totp_secret   TEXT    NOT NULL,          -- base32 (RFC 4648)
    mfa_enabled   BOOLEAN NOT NULL DEFAULT FALSE,
    role          TEXT    NOT NULL DEFAULT 'admin',
    created_at    BIGINT  NOT NULL           -- unix ns
);

CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT   PRIMARY KEY,           -- sha256(raw cookie value), base64
    username   TEXT   NOT NULL REFERENCES users(username) ON DELETE CASCADE,
    csrf_token TEXT   NOT NULL,              -- random, base64url
    created_at BIGINT NOT NULL,              -- unix ns
    expires_at BIGINT NOT NULL               -- unix ns
);
CREATE INDEX IF NOT EXISTS sessions_expires_at_idx ON sessions (expires_at);
