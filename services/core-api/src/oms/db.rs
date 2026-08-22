//! Postgres shell for the OMS: connection wiring (discrete `PG*` env parts, no
//! password in a URL — mirrors `consolidator::db`) and the single transactional
//! `process` that dedups, folds, and persists one broker update.

use std::str::FromStr;

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::proto::orders::OrderEvent;
use rust_decimal::Decimal;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;
use tracing::warn;

use crate::oms::state::{apply, OrderState, SubmissionRecord};

/// Postgres connection parameters, each an env var with a dev-safe default.
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
    pub fn from_env() -> Self {
        Self {
            host: common::config::env_or("PGHOST", "localhost"),
            port: common::config::env_parse("PGPORT", 5432),
            user: common::config::env_or("PGUSER", "trading"),
            password: common::config::env_or("PGPASSWORD", "trading"),
            database: common::config::env_or("PGDATABASE", "trading"),
        }
    }
}

fn build_options(cfg: &PgConfig) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(&cfg.database)
}

/// Open a pooled connection to the configured database.
pub async fn connect(cfg: &PgConfig) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 8u32))
        .connect_with(build_options(cfg))
        .await
}

/// Apply the embedded migrations (idempotent). Runs before the consume loop.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

/// The result of processing one broker update.
pub enum Processed {
    /// The update's idempotency key was already in the ledger — nothing done.
    Duplicate,
    /// Recorded, but informational or guard-rejected: no `OrderEvent` to emit.
    NoChange,
    /// The lifecycle advanced — produce this `OrderEvent`.
    Emit(Box<OrderEvent>),
}

/// Process one broker update in a single transaction: dedup via the ledger,
/// fold through the pure state machine, and upsert the projection. Returns the
/// `OrderEvent` to produce (if the lifecycle advanced). The offset is committed
/// by the caller only after this returns `Ok`, so a crash reprocesses and the
/// ledger dedups (at-least-once).
pub async fn process(pool: &PgPool, u: &BrokerOrderUpdate) -> Result<Processed, sqlx::Error> {
    let order_id = order_id_of(u);
    let mut tx = pool.begin().await?;

    // Serialize ALL processing for this order_id across workers. Prod runs 2
    // `core-api` replicas in one consumer group; a Kafka rebalance-overlap window
    // can put two events for the same order in flight at once. The `FOR UPDATE`
    // in `load_order` only locks an EXISTING row, so a brand-new order's first
    // events could otherwise both fold from `None` and the loser would overwrite
    // the winner's more-advanced state, bypassing the monotonic guard exactly
    // where it's least protected. An advisory xact lock (auto-released on
    // commit/rollback) serializes order creation too. `hashtext` collisions only
    // over-serialize two unrelated orders occasionally — harmless.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(&order_id)
        .execute(&mut *tx)
        .await?;

    // Dedup ledger: 0 rows affected ⇒ this key was already processed.
    let inserted = sqlx::query(
        "INSERT INTO oms_order_events (idempotency_key, order_id, event, ts_ns)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (idempotency_key) DO NOTHING",
    )
    .bind(&u.idempotency_key)
    .bind(&order_id)
    .bind(&u.event)
    .bind(u.ts_event_ns)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(Processed::Duplicate);
    }

    let current = load_order(&mut tx, &order_id).await?;
    let record = load_submission(&mut tx, &order_id).await?;
    let outcome = apply(current, u, &record);
    upsert_order(&mut tx, &outcome.next, &record).await?;
    tx.commit().await?;

    match outcome.emit {
        Some(event) => Ok(Processed::Emit(Box::new(event))),
        None => Ok(Processed::NoChange),
    }
}

fn order_id_of(u: &BrokerOrderUpdate) -> String {
    if !u.client_order_id.is_empty() {
        u.client_order_id.clone()
    } else {
        u.broker_order_id.clone()
    }
}

/// A decimal string as an optional `Decimal`. Empty ⇒ `None` (the expected
/// "absent" case). Non-empty-but-unparseable ⇒ also `None`, but that must never
/// happen — slice A normalizes money to a canonical decimal or "" — so it is
/// logged and metered rather than silently collapsed to a fabricated value: it
/// would signal an upstream bug and a divergence from the `OrderEvent` already
/// produced from the raw string.
fn opt_decimal(text: &str, field: &str) -> Option<Decimal> {
    if text.is_empty() {
        return None;
    }
    match Decimal::from_str(text) {
        Ok(d) => Some(d),
        Err(_) => {
            warn!(
                field,
                value = text,
                "unparseable decimal in OMS projection; persisting as absent"
            );
            metrics::counter!("oms_decimal_parse_errors_total").increment(1);
            None
        }
    }
}

fn decimal_or_zero(text: &str, field: &str) -> Decimal {
    opt_decimal(text, field).unwrap_or(Decimal::ZERO)
}

fn decimal_to_string(d: Decimal) -> String {
    d.to_string()
}

/// Load the current projection for `order_id`, locking the row so a concurrent
/// worker can't interleave a stale fold (`FOR UPDATE`).
async fn load_order(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    order_id: &str,
) -> Result<Option<OrderState>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT order_id, broker_order_id, instrument_id, side, status, qty,
                filled_qty, avg_fill_px, limit_px, reason, ts_ns
         FROM oms_orders WHERE order_id = $1 FOR UPDATE",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(row.map(|r| OrderState {
        order_id: r.get("order_id"),
        broker_order_id: r.get("broker_order_id"),
        instrument_id: r.get("instrument_id"),
        side: r.get::<i16, _>("side") as i32,
        status: r.get::<i16, _>("status") as i32,
        qty: decimal_to_string(r.get::<Decimal, _>("qty")),
        filled_qty: decimal_to_string(r.get::<Decimal, _>("filled_qty")),
        avg_fill_px: r
            .get::<Option<Decimal>, _>("avg_fill_px")
            .map(decimal_to_string)
            .unwrap_or_default(),
        limit_px: r
            .get::<Option<Decimal>, _>("limit_px")
            .map(decimal_to_string)
            .unwrap_or_default(),
        reason: r.get("reason"),
        ts_ns: r.get("ts_ns"),
    }))
}

/// What our own records say about who submitted this order.
///
/// Two ids are tried, and the second is the one that is easy to miss. A
/// protective leg is `capy-<uuid>-prot-<n>` and has no `order_submissions` row
/// of its own — the ENTRY's row carries `protective_order_id` — so looking up
/// only the leg's id finds nothing and the order guarding a bot's position gets
/// attributed to nobody. Falling back to the entry gives the leg the same
/// attribution as the position it protects, which is what it is.
///
/// The entry's own row wins when both match, via the `ORDER BY`, so a leg never
/// shadows its parent.
async fn load_submission(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    order_id: &str,
) -> Result<SubmissionRecord, sqlx::Error> {
    let entry = crate::oms::state::protected_entry_id(order_id).unwrap_or("");
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT strategy_id FROM order_submissions
          WHERE client_order_id = $1 OR ($2 <> '' AND client_order_id = $2)
          ORDER BY (client_order_id = $1) DESC
          LIMIT 1",
    )
    .bind(order_id)
    .bind(entry)
    .fetch_optional(&mut **tx)
    .await?;

    Ok(match row {
        Some((strategy_id,)) => SubmissionRecord::Ours { strategy_id },
        None => SubmissionRecord::None,
    })
}

/// Upsert the projection.
///
/// `origin` is derived from the order id (`state::origin_of`) rather than
/// hardcoded to MANUAL as it was through Phase 2 — an order the broker reports
/// that this platform never minted an id for is EXTERNAL, and saying so is the
/// difference between a ledger that records someone else's trade as the
/// operator's and one that does not.
///
/// It is in the `ON CONFLICT` update list deliberately. Left out, an order
/// would keep whatever it was classified as the first time it was seen, so a
/// row written before this change would stay MANUAL forever no matter how many
/// updates arrived — silently, because every other column refreshes perfectly
/// well around it. The migration fixes the rows already stored; this stops new
/// updates from re-staling them.
async fn upsert_order(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    s: &OrderState,
    record: &SubmissionRecord,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO oms_orders
           (order_id, broker_order_id, instrument_id, side, status, origin,
            qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, now())
         ON CONFLICT (order_id) DO UPDATE SET
            broker_order_id = EXCLUDED.broker_order_id,
            instrument_id   = EXCLUDED.instrument_id,
            side            = EXCLUDED.side,
            status          = EXCLUDED.status,
            origin          = EXCLUDED.origin,
            qty             = EXCLUDED.qty,
            filled_qty      = EXCLUDED.filled_qty,
            avg_fill_px     = EXCLUDED.avg_fill_px,
            limit_px        = EXCLUDED.limit_px,
            reason          = EXCLUDED.reason,
            ts_ns           = EXCLUDED.ts_ns,
            updated_at      = now()",
    )
    .bind(&s.order_id)
    .bind(&s.broker_order_id)
    .bind(&s.instrument_id)
    .bind(s.side as i16)
    .bind(s.status as i16)
    .bind(crate::oms::state::attribute(&s.order_id, record).0 as i16)
    .bind(decimal_or_zero(&s.qty, "qty"))
    .bind(decimal_or_zero(&s.filled_qty, "filled_qty"))
    .bind(opt_decimal(&s.avg_fill_px, "avg_fill_px"))
    .bind(opt_decimal(&s.limit_px, "limit_px"))
    .bind(&s.reason)
    .bind(s.ts_ns)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_options_maps_every_part() {
        let cfg = PgConfig {
            host: "db.internal".to_string(),
            port: 6000,
            user: "someone".to_string(),
            password: "secret".to_string(),
            database: "trading".to_string(),
        };
        let opts = build_options(&cfg);
        assert_eq!(opts.get_host(), "db.internal");
        assert_eq!(opts.get_port(), 6000);
        assert_eq!(opts.get_username(), "someone");
        assert_eq!(opts.get_database(), Some("trading"));
    }

    #[test]
    fn decimal_helpers_round_trip_and_degrade() {
        assert_eq!(opt_decimal("", "qty"), None);
        assert_eq!(opt_decimal("not-a-number", "qty"), None);
        assert_eq!(decimal_or_zero("", "qty"), Decimal::ZERO);
        assert_eq!(
            decimal_to_string(opt_decimal("140.50", "px").unwrap()),
            "140.50"
        );
    }
}
