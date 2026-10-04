//! The `banking` database: provisioning, migrations and every query.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;

use crate::classify::Totals;
use crate::config::PgConfig;

fn options(cfg: &PgConfig, database: &str) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(database)
}

/// Create the database if it does not exist (this service is its only
/// user, so it provisions it, like the consolidator does `marketdata`).
/// A concurrent creator winning the race (42P04) counts as success.
pub async fn ensure_database(cfg: &PgConfig) -> Result<(), sqlx::Error> {
    if PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options(cfg, &cfg.database))
        .await
        .is_ok()
    {
        return Ok(());
    }
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options(cfg, "postgres"))
        .await?;
    let quoted = cfg.database.replace('"', "\"\"");
    match sqlx::query(&format!("CREATE DATABASE \"{quoted}\""))
        .execute(&admin)
        .await
    {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42P04") => Ok(()),
        Err(e) => Err(e),
    }
}

pub async fn connect(cfg: &PgConfig) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options(cfg, &cfg.database))
        .await
}

pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

/// An item as stored, token still sealed.
pub struct SealedItem {
    pub item_id: String,
    pub token_sealed: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemView {
    pub item_id: String,
    pub institution_id: Option<String>,
    pub institution_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_error_code: Option<String>,
    pub last_error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountView {
    pub account_id: String,
    pub item_id: String,
    pub name: String,
    pub official_name: Option<String>,
    pub mask: Option<String>,
    pub plaid_type: String,
    pub subtype: Option<String>,
    pub asset_class: String,
    pub current: Option<Decimal>,
    pub available: Option<Decimal>,
    pub credit_limit: Option<Decimal>,
    pub currency: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// An account as a sync writes it.
#[derive(Debug, Clone)]
pub struct AccountWrite {
    pub account_id: String,
    pub name: String,
    pub official_name: Option<String>,
    pub mask: Option<String>,
    pub plaid_type: String,
    pub subtype: Option<String>,
    pub asset_class: String,
    pub current: Option<Decimal>,
    pub available: Option<Decimal>,
    pub credit_limit: Option<Decimal>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotView {
    pub day: NaiveDate,
    pub assets: Decimal,
    pub liabilities: Decimal,
    pub net_worth: Decimal,
}

pub async fn insert_item(
    pool: &PgPool,
    item_id: &str,
    institution_id: Option<&str>,
    institution_name: Option<&str>,
    token_sealed: &[u8],
) -> Result<(), sqlx::Error> {
    // Re-linking returns a NEW item id from Plaid, so a conflict here means
    // the same exchange was replayed; keep the newest token.
    sqlx::query(
        "INSERT INTO items (item_id, institution_id, institution_name, token_sealed)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (item_id) DO UPDATE SET token_sealed = EXCLUDED.token_sealed,
           institution_id = COALESCE(EXCLUDED.institution_id, items.institution_id),
           institution_name = COALESCE(EXCLUDED.institution_name, items.institution_name)",
    )
    .bind(item_id)
    .bind(institution_id)
    .bind(institution_name)
    .bind(token_sealed)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn sealed_items(pool: &PgPool) -> Result<Vec<SealedItem>, sqlx::Error> {
    let rows = sqlx::query("SELECT item_id, token_sealed FROM items ORDER BY created_at")
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok(SealedItem {
                item_id: r.try_get("item_id")?,
                token_sealed: r.try_get("token_sealed")?,
            })
        })
        .collect()
}

pub async fn sealed_item(pool: &PgPool, item_id: &str) -> Result<Option<SealedItem>, sqlx::Error> {
    let row = sqlx::query("SELECT item_id, token_sealed FROM items WHERE item_id = $1")
        .bind(item_id)
        .fetch_optional(pool)
        .await?;
    row.map(|r| {
        Ok(SealedItem {
            item_id: r.try_get("item_id")?,
            token_sealed: r.try_get("token_sealed")?,
        })
    })
    .transpose()
}

/// Replace an item's accounts with what Plaid just reported, in one
/// transaction: upsert each, drop any the item no longer has, and clear
/// (or set) the item's error.
pub async fn store_sync(
    pool: &PgPool,
    item_id: &str,
    institution_id: Option<&str>,
    accounts: &[AccountWrite],
    item_error: Option<(&str, &str)>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let ids: Vec<&str> = accounts.iter().map(|a| a.account_id.as_str()).collect();
    sqlx::query("DELETE FROM accounts WHERE item_id = $1 AND NOT (account_id = ANY($2))")
        .bind(item_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for a in accounts {
        sqlx::query(
            "INSERT INTO accounts (account_id, item_id, name, official_name, mask, plaid_type,
               subtype, asset_class, current, available, credit_limit, currency, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, now())
             ON CONFLICT (account_id) DO UPDATE SET item_id = EXCLUDED.item_id,
               name = EXCLUDED.name, official_name = EXCLUDED.official_name,
               mask = EXCLUDED.mask, plaid_type = EXCLUDED.plaid_type,
               subtype = EXCLUDED.subtype, asset_class = EXCLUDED.asset_class,
               current = EXCLUDED.current, available = EXCLUDED.available,
               credit_limit = EXCLUDED.credit_limit, currency = EXCLUDED.currency,
               updated_at = now()",
        )
        .bind(&a.account_id)
        .bind(item_id)
        .bind(&a.name)
        .bind(&a.official_name)
        .bind(&a.mask)
        .bind(&a.plaid_type)
        .bind(&a.subtype)
        .bind(&a.asset_class)
        .bind(a.current)
        .bind(a.available)
        .bind(a.credit_limit)
        .bind(&a.currency)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE items SET last_synced_at = now(),
           institution_id = COALESCE($2, institution_id),
           last_error_code = $3, last_error_message = $4
         WHERE item_id = $1",
    )
    .bind(item_id)
    .bind(institution_id)
    .bind(item_error.map(|e| e.0))
    .bind(item_error.map(|e| e.1))
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Record a failed sync without touching the last good balances.
pub async fn store_sync_error(
    pool: &PgPool,
    item_id: &str,
    code: &str,
    message: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE items SET last_error_code = $2, last_error_message = $3 WHERE item_id = $1",
    )
    .bind(item_id)
    .bind(code)
    .bind(message)
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete an item and (by cascade) its accounts. Returns whether it existed.
pub async fn delete_item(pool: &PgPool, item_id: &str) -> Result<bool, sqlx::Error> {
    let r = sqlx::query("DELETE FROM items WHERE item_id = $1")
        .bind(item_id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn items(pool: &PgPool) -> Result<Vec<ItemView>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT item_id, institution_id, institution_name, created_at, last_synced_at,
                last_error_code, last_error_message
         FROM items ORDER BY institution_name NULLS LAST, created_at",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(ItemView {
                item_id: r.try_get("item_id")?,
                institution_id: r.try_get("institution_id")?,
                institution_name: r.try_get("institution_name")?,
                created_at: r.try_get("created_at")?,
                last_synced_at: r.try_get("last_synced_at")?,
                last_error_code: r.try_get("last_error_code")?,
                last_error_message: r.try_get("last_error_message")?,
            })
        })
        .collect()
}

pub async fn accounts(pool: &PgPool) -> Result<Vec<AccountView>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT account_id, item_id, name, official_name, mask, plaid_type, subtype,
                asset_class, current, available, credit_limit, currency, updated_at
         FROM accounts ORDER BY asset_class, name",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(AccountView {
                account_id: r.try_get("account_id")?,
                item_id: r.try_get("item_id")?,
                name: r.try_get("name")?,
                official_name: r.try_get("official_name")?,
                mask: r.try_get("mask")?,
                plaid_type: r.try_get("plaid_type")?,
                subtype: r.try_get("subtype")?,
                asset_class: r.try_get("asset_class")?,
                current: r.try_get("current")?,
                available: r.try_get("available")?,
                credit_limit: r.try_get("credit_limit")?,
                currency: r.try_get("currency")?,
                updated_at: r.try_get("updated_at")?,
            })
        })
        .collect()
}

pub async fn upsert_snapshot(pool: &PgPool, day: NaiveDate, t: &Totals) -> Result<(), sqlx::Error> {
    let by_class: BTreeMap<&str, String> = t
        .by_class
        .iter()
        .map(|(k, v)| (*k, v.to_string()))
        .collect();
    sqlx::query(
        "INSERT INTO snapshots (day, assets, liabilities, net_worth, by_class, taken_at)
         VALUES ($1, $2, $3, $4, $5::jsonb, now())
         ON CONFLICT (day) DO UPDATE SET assets = EXCLUDED.assets,
           liabilities = EXCLUDED.liabilities, net_worth = EXCLUDED.net_worth,
           by_class = EXCLUDED.by_class, taken_at = now()",
    )
    .bind(day)
    .bind(t.assets)
    .bind(t.liabilities)
    .bind(t.net_worth)
    .bind(serde_json::to_string(&by_class).unwrap_or_else(|_| "{}".into()))
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn history(pool: &PgPool, since: NaiveDate) -> Result<Vec<SnapshotView>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT day, assets, liabilities, net_worth FROM snapshots WHERE day >= $1 ORDER BY day",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(SnapshotView {
                day: r.try_get("day")?,
                assets: r.try_get("assets")?,
                liabilities: r.try_get("liabilities")?,
                net_worth: r.try_get("net_worth")?,
            })
        })
        .collect()
}
