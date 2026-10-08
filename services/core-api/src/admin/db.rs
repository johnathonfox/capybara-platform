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

/// One `admin_actions` row, as `GET /admin/actions` returns it (gap #82).
/// `result` is verbatim: the sweep's serialized summary (quantities already
/// decimal strings), `{"status":"started"}` for a panic's start marker, or
/// JSON null when the summary could not be serialized.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AdminActionRow {
    pub id: i64,
    pub action: String,
    pub username: String,
    pub result: serde_json::Value,
    pub ts_ns: i64,
}

/// The newest `limit` rows (walking the primary key) and the total count.
pub async fn list_admin_actions(
    pool: &PgPool,
    limit: i64,
) -> Result<(Vec<AdminActionRow>, i64), sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT id, action, username, result, ts_ns FROM admin_actions ORDER BY id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| AdminActionRow {
        id: r.get("id"),
        action: r.get("action"),
        username: r.get("username"),
        result: r
            .get::<Option<serde_json::Value>, _>("result")
            .unwrap_or(serde_json::Value::Null),
        ts_ns: r.get("ts_ns"),
    })
    .collect();
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_actions")
        .fetch_one(pool)
        .await?;
    Ok((rows, total))
}
