//! The submission-intent ledger (`order_submissions`) and rejection audit
//! (`order_rejections`), plus the net-position read over B's `oms_orders`. The
//! write-ahead INSERT is the pre-vendor dedup point; `oms_orders` stays B's.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};
use std::str::FromStr;

use crate::risk::request::OrderRequest;

pub struct SubmissionRow {
    pub client_order_id: String,
    pub status: String,
    pub broker_order_id: Option<String>,
}

pub enum WriteAhead {
    Inserted,
    Duplicate(SubmissionRow),
}

fn side_code(side: &str) -> i16 {
    match side {
        "buy" => 1,
        "sell" => 2,
        _ => 0,
    }
}

/// Insert the pending intent row. `ON CONFLICT DO NOTHING`: 0 rows ⇒ this
/// client_order_id was already submitted — load and return the prior row so the
/// caller returns the earlier result instead of re-submitting.
pub async fn write_ahead(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
    strategy_id: Option<&str>,
    strategy_version: Option<i32>,
) -> Result<WriteAhead, sqlx::Error> {
    let request = serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null);
    // R-BL9: the post-fill protective stop LEVEL, read straight off the request
    // rather than passed in as yet another parameter. It is already validated
    // as a decimal at the boundary (`submit::http`), so an unparseable value
    // here would be a server-side construction bug -- and `None` is the right
    // answer for it either way, because storing a garbage level is worse than
    // storing none: the sweep would then try to place a nonsense stop.
    let protective_stop_px: Option<Decimal> = req
        .protective_stop_px
        .as_deref()
        .and_then(|s| Decimal::from_str(s).ok());

    let inserted = sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted,
            strategy_id, strategy_version, protective_stop_px)
         VALUES ($1,$2,$3,$4,'pending', extract(epoch from now())::bigint * 1000000000, $5, $6, $7)
         ON CONFLICT (client_order_id) DO NOTHING",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(side_code(&req.side))
    .bind(&request)
    .bind(strategy_id)
    .bind(strategy_version)
    .bind(protective_stop_px)
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 1 {
        return Ok(WriteAhead::Inserted);
    }
    let row = sqlx::query(
        "SELECT client_order_id, status, broker_order_id FROM order_submissions WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .fetch_one(pool)
    .await?;
    Ok(WriteAhead::Duplicate(SubmissionRow {
        client_order_id: row.get("client_order_id"),
        status: row.get("status"),
        broker_order_id: row.get("broker_order_id"),
    }))
}

pub async fn mark_submitted(
    pool: &PgPool,
    client_order_id: &str,
    broker_order_id: &str,
    http_status: i16,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE order_submissions SET status='submitted', broker_order_id=$2,
                http_status=$3, updated_at=now() WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .bind(broker_order_id)
    .bind(http_status)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_status(
    pool: &PgPool,
    client_order_id: &str,
    status: &str,
    http_status: i16,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE order_submissions SET status=$2, http_status=$3, updated_at=now()
         WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .bind(status)
    .bind(http_status)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_rejection(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
    codes: &[&str],
    messages: &serde_json::Value,
    ts_ns: i64,
) -> Result<(), sqlx::Error> {
    let request = serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null);
    let codes: Vec<String> = codes.iter().map(|s| s.to_string()).collect();
    sqlx::query(
        "INSERT INTO order_rejections
           (client_order_id, instrument_id, request, codes, messages, ts_ns)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(&request)
    .bind(&codes)
    .bind(messages)
    .bind(ts_ns)
    .execute(pool)
    .await?;
    Ok(())
}

/// Net filled position for an instrument over B's projection: Σ filled buys −
/// Σ filled sells, CORRECTED by `position_adjustments`. Side 1 = buy, 2 = sell
/// (mirrors the OMS `Side` codes).
///
/// The adjustment term is B5-BL9. Alpaca shaves its crypto taker fee in kind on
/// the buy, so `oms_orders`' broker-reported `filled_qty` overstates what we
/// actually received and a round trip leaves permanent dust behind. The
/// correction is the broker's own `CFEE` record, not an inference.
pub async fn net_position(pool: &PgPool, instrument_id: &str) -> Result<Decimal, sqlx::Error> {
    // Both terms live in ONE statement, not two queries. A second query would
    // introduce a failure mode where the order sum succeeds and the adjustment
    // sum does not, and the tempting fallback -- treat adjustments as zero --
    // is precisely the silent wrong number this change exists to remove.
    //
    // The EXISTS guard is NOT redundant. `ingest_adjustments` walks a lookback
    // WINDOW over broker activities, with no requirement that the fills a fee
    // corrects are in our ledger. Found live 2026-08-06: a fresh ledger pointed
    // at an account with existing fee history applied two CFEE rows from two
    // days earlier to a brand-new position -- broker 0.0001995, ledger
    // 0.0001990. The first run of this feature against ANY real account hits
    // that. A fee always posts after the fill it belongs to, so requiring a
    // preceding fill never rejects a legitimate correction.
    let row = sqlx::query(
        "SELECT COALESCE((SELECT SUM(CASE WHEN side=1 THEN filled_qty
                                          WHEN side=2 THEN -filled_qty ELSE 0 END)
                          FROM oms_orders WHERE instrument_id=$1), 0)
              + COALESCE((SELECT SUM(a.qty_delta)
                          FROM position_adjustments a
                          WHERE a.instrument_id=$1
                            AND EXISTS (SELECT 1 FROM oms_orders o
                                        WHERE o.instrument_id = a.instrument_id
                                          AND o.ts_ns <= a.ts_ns
                                          AND o.filled_qty > 0)), 0)
                AS net",
    )
    .bind(instrument_id)
    .fetch_one(pool)
    .await?;
    Ok(row.get::<Decimal, _>("net"))
}

/// Every instrument with a non-zero net CORRECTED position — the all-rows
/// analogue of `net_position(id)`. Used by the admin flatten-all sweep and the
/// panic sweep to enumerate what needs closing; a zero-net instrument is
/// already flat and excluded (idempotency: a repeat flatten-all on a flat book
/// enumerates nothing).
///
/// The `HAVING` filter applies to the COMBINED order + adjustment sum, which is
/// what makes a fee-dust-only instrument disappear from the sweep instead of
/// being enumerated forever as something that needs closing. That was the
/// B5-BL9 panic-screen symptom.
///
/// `ORDER BY instrument_id`: the panic sweep (`admin::panic::panic_all`) walks
/// this list one instrument at a time and can be aborted mid-sweep (client
/// disconnect, deploy). Without a deterministic order, which instruments got
/// swept before an abort — and the order `unprotected` names them in — would
/// be whatever the query planner's hash aggregate happened to yield, making a
/// partial outcome unreproducible.
pub async fn net_positions(pool: &PgPool) -> Result<Vec<(String, Decimal)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT instrument_id, SUM(delta) AS net FROM (
             SELECT instrument_id,
                    CASE WHEN side=1 THEN filled_qty
                         WHEN side=2 THEN -filled_qty ELSE 0 END AS delta
             FROM oms_orders
             UNION ALL
             SELECT a.instrument_id, a.qty_delta AS delta
             FROM position_adjustments a
             WHERE EXISTS (SELECT 1 FROM oms_orders o
                           WHERE o.instrument_id = a.instrument_id
                             AND o.ts_ns <= a.ts_ns
                             AND o.filled_qty > 0)
         ) t
         GROUP BY instrument_id
         HAVING SUM(delta) <> 0
         ORDER BY instrument_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("instrument_id"),
                r.get::<Decimal, _>("net"),
            )
        })
        .collect())
}

/// One `pending` intent row awaiting broker confirmation (reconcile, slice E).
pub struct PendingRow {
    pub client_order_id: String,
    pub ts_submitted: i64,
}

/// All submission rows still `pending` — a write-ahead that never reached
/// `mark_submitted` (crash-after-submit). Reconcile resolves each against
/// broker truth to `submitted` or `failed`.
pub async fn pending_submissions(pool: &PgPool) -> Result<Vec<PendingRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT client_order_id, ts_submitted FROM order_submissions WHERE status = 'pending'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| PendingRow {
            client_order_id: r.get("client_order_id"),
            ts_submitted: r.get("ts_submitted"),
        })
        .collect())
}

#[derive(serde::Serialize)]
struct RequestEcho<'a> {
    instrument_id: &'a str,
    side: &'a str,
    order_type: &'a str,
    order_class: &'a str,
    qty: &'a Option<String>,
    notional: &'a Option<String>,
    limit_price: &'a Option<String>,
    stop_price: &'a Option<String>,
    time_in_force: &'a str,
    strategy_id: &'a Option<String>,
}

impl<'a> From<&'a OrderRequest> for RequestEcho<'a> {
    fn from(r: &'a OrderRequest) -> Self {
        Self {
            instrument_id: &r.instrument_id,
            side: &r.side,
            order_type: &r.order_type,
            order_class: &r.order_class,
            qty: &r.qty,
            notional: &r.notional,
            limit_price: &r.limit_price,
            stop_price: &r.stop_price,
            time_in_force: &r.time_in_force,
            strategy_id: &r.strategy_id,
        }
    }
}
