//! users + server-side sessions. Runtime sqlx queries (matches submit/db.rs).
//! Only the sha256 of a session cookie is stored (`token_hash`), never the raw
//! token.

use sqlx::{PgPool, Row};

pub struct User {
    pub username: String,
    pub password_hash: String,
    pub totp_secret: String,
    pub mfa_enabled: bool,
    pub role: String,
}

/// A live (unexpired) session joined to its user's role.
pub struct SessionRow {
    pub username: String,
    pub role: String,
    pub csrf_token: String,
    pub expires_at: i64,
}

pub async fn user_count(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let row = sqlx::query("SELECT COUNT(*) AS n FROM users")
        .fetch_one(pool)
        .await?;
    Ok(row.get::<i64, _>("n"))
}

pub async fn create_user(
    pool: &PgPool,
    username: &str,
    password_hash: &str,
    totp_secret: &str,
    role: &str,
    now_ns: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO users (username, password_hash, totp_secret, mfa_enabled, role, created_at)
         VALUES ($1,$2,$3,FALSE,$4,$5)",
    )
    .bind(username)
    .bind(password_hash)
    .bind(totp_secret)
    .bind(role)
    .bind(now_ns)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically create the bootstrap admin iff no user exists yet. Returns `true`
/// if this call created the user, `false` if one already existed. A
/// transaction-scoped advisory lock serializes concurrent /auth/setup calls so
/// the single-bootstrap invariant holds even under a race (a plain
/// count-then-insert is not atomic).
pub async fn create_admin_if_first(
    pool: &PgPool,
    username: &str,
    password_hash: &str,
    totp_secret: &str,
    role: &str,
    now_ns: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Fixed key namespacing the setup critical section; released on commit/rollback.
    sqlx::query("SELECT pg_advisory_xact_lock(4242424242)")
        .execute(&mut *tx)
        .await?;
    let n: i64 = sqlx::query("SELECT COUNT(*) AS n FROM users")
        .fetch_one(&mut *tx)
        .await?
        .get::<i64, _>("n");
    if n > 0 {
        return Ok(false); // tx drops → rollback → lock released
    }
    sqlx::query(
        "INSERT INTO users (username, password_hash, totp_secret, mfa_enabled, role, created_at)
         VALUES ($1,$2,$3,FALSE,$4,$5)",
    )
    .bind(username)
    .bind(password_hash)
    .bind(totp_secret)
    .bind(role)
    .bind(now_ns)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn get_user(pool: &PgPool, username: &str) -> Result<Option<User>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT username, password_hash, totp_secret, mfa_enabled, role
         FROM users WHERE username=$1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| User {
        username: r.get("username"),
        password_hash: r.get("password_hash"),
        totp_secret: r.get("totp_secret"),
        mfa_enabled: r.get("mfa_enabled"),
        role: r.get("role"),
    }))
}

pub async fn activate_mfa(pool: &PgPool, username: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE users SET mfa_enabled=TRUE WHERE username=$1")
        .bind(username)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn create_session(
    pool: &PgPool,
    token_hash: &str,
    username: &str,
    csrf_token: &str,
    created_at: i64,
    expires_at: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO sessions (token_hash, username, csrf_token, created_at, expires_at)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(token_hash)
    .bind(username)
    .bind(csrf_token)
    .bind(created_at)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Live session by token hash, or None if absent or expired
/// (`expires_at <= now_ns`).
pub async fn get_session(
    pool: &PgPool,
    token_hash: &str,
    now_ns: i64,
) -> Result<Option<SessionRow>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT s.username, s.csrf_token, s.expires_at, u.role
         FROM sessions s JOIN users u ON u.username = s.username
         WHERE s.token_hash=$1 AND s.expires_at > $2",
    )
    .bind(token_hash)
    .bind(now_ns)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| SessionRow {
        username: r.get("username"),
        role: r.get("role"),
        csrf_token: r.get("csrf_token"),
        expires_at: r.get("expires_at"),
    }))
}

pub async fn delete_session(pool: &PgPool, token_hash: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE token_hash=$1")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}
