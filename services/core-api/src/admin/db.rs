//! The `admin_actions` audit ledger — one best-effort row per admin sweep
//! (cancel-all / flatten-all / panic), written after the sweep completes.

use sqlx::PgPool;

pub async fn record_admin_action(
    pool: &PgPool,
    action: &str,
    username: &str,
    result: &serde_json::Value,
    ts_ns: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO admin_actions (action, username, result, ts_ns) VALUES ($1,$2,$3,$4)")
        .bind(action)
        .bind(username)
        .bind(result)
        .bind(ts_ns)
        .execute(pool)
        .await?;
    Ok(())
}
