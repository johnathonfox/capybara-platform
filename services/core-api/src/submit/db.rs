//! The submission-intent ledger (`order_submissions`) and rejection audit
//! (`order_rejections`), plus the net-position read over B's `oms_orders`. The
//! write-ahead INSERT is the pre-vendor dedup point; `oms_orders` stays B's.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};
use std::str::FromStr;

use crate::risk::request::{OrderRequest, StopLoss, TakeProfit};

/// Who places the broker-held protection for an entry.
///
/// The two were conflated in one column and that conflation was `F-7`:
/// `protective_stop_px` meant BOTH "the level to protect" and "core-api must
/// place it after the fill". Only the crypto shape needs the second meaning,
/// so an equity recorded neither — and became invisible to the sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionShape {
    /// The broker holds it as a bracket/OTO leg, atomic with the entry.
    /// Equities. Core-api never places one of these; the sweep only RE-arms it
    /// if the broker stops holding it.
    Attached,
    /// Core-api places a standalone stop once the position exists. Crypto,
    /// because Alpaca refuses an attached bracket there (R-BL9).
    PostFill,
}

impl ProtectionShape {
    /// The `protection_shape` column value. A legacy NULL reads back as
    /// [`ProtectionShape::PostFill`] — every row written before this column
    /// existed was crypto, because that was the only shape that recorded a
    /// level at all.
    pub fn as_str(self) -> &'static str {
        match self {
            ProtectionShape::Attached => "attached",
            ProtectionShape::PostFill => "post_fill",
        }
    }

    pub fn from_db(raw: Option<&str>) -> Self {
        match raw {
            Some("attached") => ProtectionShape::Attached,
            _ => ProtectionShape::PostFill,
        }
    }
}

/// The level this order wants protected, and who will hold it.
///
/// Reads the order as submitted — no wire change and no caller change. A
/// bracket already states its stop in `stop_loss.stop_price`; taking the level
/// from there is what lets the sweep see an equity position, while what is sent
/// to the broker stays byte-identical.
///
/// An unparseable level yields `None`: the boundary already validated
/// `protective_stop_px` (`submit::http`), so a bad value here is a
/// server-side construction bug, and a nonsense stop is worse than none.
pub fn derive_protection(req: &OrderRequest) -> Option<(Decimal, ProtectionShape)> {
    if let Some(sl) = req.stop_loss.as_ref() {
        return Decimal::from_str(&sl.stop_price)
            .ok()
            .map(|px| (px, ProtectionShape::Attached));
    }
    req.protective_stop_px
        .as_deref()
        .and_then(|s| Decimal::from_str(s).ok())
        .map(|px| (px, ProtectionShape::PostFill))
}

pub struct SubmissionRow {
    pub client_order_id: String,
    pub status: String,
    pub broker_order_id: Option<String>,
    /// The `RequestEcho` the row was written with, so a same-key replay can
    /// be judged against the order it claims to repeat (`same_request`).
    /// `None` only for a row whose echo could not be serialized at write time.
    pub request: Option<serde_json::Value>,
}

/// The audit echo of a request, as `write_ahead` stores it and `same_request`
/// compares it. One function so the two can never drift.
pub fn request_echo(req: &OrderRequest) -> serde_json::Value {
    serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null)
}

/// Whether `req` is the order `row` was written for. `serde_json::Value`
/// equality: key order does not matter, every value does, and a row with no
/// echo matches nothing — it cannot vouch for what it does not hold.
pub fn same_request(row: &SubmissionRow, req: &OrderRequest) -> bool {
    match row.request.as_ref() {
        Some(stored) if !stored.is_null() => *stored == request_echo(req),
        _ => false,
    }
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
    let request = request_echo(req);
    // R-BL9: the post-fill protective stop LEVEL, read straight off the request
    // rather than passed in as yet another parameter. It is already validated
    // as a decimal at the boundary (`submit::http`), so an unparseable value
    // here would be a server-side construction bug -- and `None` is the right
    // answer for it either way, because storing a garbage level is worse than
    // storing none: the sweep would then try to place a nonsense stop.
    let protection = derive_protection(req);
    let protective_stop_px: Option<Decimal> = protection.map(|(px, _)| px);
    let protection_shape: Option<&str> = protection.map(|(_, shape)| shape.as_str());

    let inserted = sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted,
            strategy_id, strategy_version, protective_stop_px, protection_shape, idea_id)
         VALUES ($1,$2,$3,$4,'pending', extract(epoch from now())::bigint * 1000000000, $5, $6, $7, $8, $9)
         ON CONFLICT (client_order_id) DO NOTHING",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(side_code(&req.side))
    .bind(&request)
    .bind(strategy_id)
    .bind(strategy_version)
    .bind(protective_stop_px)
    .bind(protection_shape)
    .bind(req.idea_id.as_deref())
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 1 {
        return Ok(WriteAhead::Inserted);
    }
    let row = sqlx::query(
        "SELECT client_order_id, status, broker_order_id, request FROM order_submissions WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .fetch_one(pool)
    .await?;
    Ok(WriteAhead::Duplicate(SubmissionRow {
        client_order_id: row.get("client_order_id"),
        status: row.get("status"),
        broker_order_id: row.get("broker_order_id"),
        request: row.get("request"),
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

/// Take back a `failed` submission for a same-key retry (#78, #82).
///
/// `failed` means the broker positively holds no order under this key, so the
/// retry may be sent again. It returns to `pending` ONLY if it is still
/// `failed` (two racing retries cannot both re-send) and ONLY if the retry
/// describes the same order as the stored request: a reused key with a
/// different body must never place that different order under the first
/// order's record.
///
/// `Ok(false)` covers both refusals; the caller re-reads the row to tell a
/// racing retry (no longer `failed`) from a different body (still `failed`).
pub async fn reclaim_failed(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
) -> Result<bool, sqlx::Error> {
    let request = serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null);
    let res = sqlx::query(
        "UPDATE order_submissions SET status = 'pending', updated_at = now()
          WHERE client_order_id = $1 AND status = 'failed' AND request = $2",
    )
    .bind(client_order_id)
    .bind(&request)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// The current status of one submission row.
pub async fn submission_status(
    pool: &PgPool,
    client_order_id: &str,
) -> Result<Option<SubmissionRow>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT client_order_id, status, broker_order_id, request FROM order_submissions WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| SubmissionRow {
        client_order_id: row.get("client_order_id"),
        status: row.get("status"),
        broker_order_id: row.get("broker_order_id"),
        request: row.get("request"),
    }))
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
    /// The bracket's profit leg. Recorded beside the stop leg because a
    /// broker rejection names one of them and the record must be able to
    /// answer which value it meant.
    take_profit: &'a Option<TakeProfit>,
    /// The bracket's stop leg, as sent. The one field here that is not the
    /// entry's own: without it the audit record of a bracket order omits the
    /// leg that constitutes its protection, which is exactly why the `F-7`
    /// fix could not be backfilled onto rows that predate it.
    stop_loss: &'a Option<StopLoss>,
    time_in_force: &'a str,
    /// Which session the caller asked for. Recorded because an order that
    /// rested unfilled in a thin pre-market book and one that never asked for
    /// that session are otherwise the same row.
    extended_hours: bool,
    strategy_id: &'a Option<String>,
    /// The other half of the attribution key. `strategy_id` alone was echoed,
    /// which recorded half of `(strategy_id, strategy_version)` — the pair the
    /// leaderboard attributes realized P&L by.
    strategy_version: &'a Option<i32>,
    /// The trade idea the operator loaded this order from (B8).
    idea_id: &'a Option<String>,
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
            take_profit: &r.take_profit,
            stop_loss: &r.stop_loss,
            time_in_force: &r.time_in_force,
            extended_hours: r.extended_hours,
            strategy_id: &r.strategy_id,
            strategy_version: &r.strategy_version,
            idea_id: &r.idea_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// The `F-7` fix, at the point the intent is recorded. An EQUITY entry
    /// carries a real attached bracket, so it never set `protective_stop_px`
    /// and the sweep could never see it. The level it wants protected is right
    /// there in the bracket's own `stop_loss` leg — recording it is what makes
    /// the position visible to the sweep, without changing one byte of what is
    /// sent to the broker.
    #[test]
    fn an_attached_bracket_records_the_level_its_stop_leg_will_hold() {
        let req = OrderRequest {
            order_class: "bracket".into(),
            stop_loss: Some(StopLoss {
                stop_price: "116.40".into(),
                limit_price: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            derive_protection(&req),
            Some((d("116.40"), ProtectionShape::Attached))
        );
    }

    /// Crypto is unchanged: Alpaca refuses an attached bracket, so the level
    /// arrives as metadata and core-api places the stop after the fill.
    #[test]
    fn a_crypto_entry_still_records_a_post_fill_shape() {
        let req = OrderRequest {
            protective_stop_px: Some("57605.76".into()),
            ..Default::default()
        };
        assert_eq!(
            derive_protection(&req),
            Some((d("57605.76"), ProtectionShape::PostFill))
        );
    }

    /// A manual order asks for no protection and must not acquire any. This is
    /// the guard on widening the column's meaning: "wants protecting" must stay
    /// something the caller said, never something inferred from silence.
    #[test]
    fn an_order_that_asked_for_no_protection_records_none() {
        assert_eq!(derive_protection(&OrderRequest::default()), None);
    }

    /// The audit record of a bracket order must contain the leg that
    /// constitutes its protection. It did not: `RequestEcho` echoed
    /// `limit_price` and `stop_price` — the ENTRY's own fields — and dropped
    /// `stop_loss` entirely, so every equity bracket in `order_submissions`
    /// recorded an order whose stop level appears nowhere. That is what made
    /// the `F-7` fix unbackfillable: the level a live bracket was holding had
    /// never been written down in any form (`docs/BACKLOG.md`, F-7).
    #[test]
    fn a_bracket_echoes_the_stop_leg_it_sent() {
        let req = OrderRequest {
            order_class: "bracket".into(),
            stop_loss: Some(StopLoss {
                stop_price: "116.40".into(),
                limit_price: None,
            }),
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert_eq!(echo["stop_loss"]["stop_price"], "116.40");
    }

    /// A `stop_loss` leg with no `limit_price` is a valid PLAIN stop, not an
    /// incomplete one (LESSONS §2 — a null here once crashed every plain-stop
    /// bracket). The echo records the null rather than omitting the key, so
    /// reading the row cannot confuse "plain stop" with "field not captured".
    #[test]
    fn a_plain_stop_leg_echoes_an_explicit_null_limit_price() {
        let req = OrderRequest {
            order_class: "bracket".into(),
            stop_loss: Some(StopLoss {
                stop_price: "116.40".into(),
                limit_price: None,
            }),
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert!(echo["stop_loss"]
            .as_object()
            .unwrap()
            .contains_key("limit_price"));
        assert!(echo["stop_loss"]["limit_price"].is_null());
    }

    /// A `stop_limit` leg carries both prices and both are recorded — the
    /// limit is what the stop actually becomes when it triggers.
    #[test]
    fn a_stop_limit_leg_echoes_both_prices() {
        let req = OrderRequest {
            order_class: "bracket".into(),
            stop_loss: Some(StopLoss {
                stop_price: "116.40".into(),
                limit_price: Some("116.00".into()),
            }),
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert_eq!(echo["stop_loss"]["stop_price"], "116.40");
        assert_eq!(echo["stop_loss"]["limit_price"], "116.00");
    }

    /// An order with no bracket echoes a null `stop_loss`, never a missing
    /// key: every row keeps the same shape, so "this order had no stop leg" is
    /// distinguishable from a row written before the field existed.
    #[test]
    fn an_order_with_no_bracket_echoes_a_null_stop_loss() {
        let echo = serde_json::to_value(RequestEcho::from(&OrderRequest::default())).unwrap();
        assert!(echo.as_object().unwrap().contains_key("stop_loss"));
        assert!(echo["stop_loss"].is_null());
    }

    /// `strategy_id` was echoed and `strategy_version` was not, which splits an
    /// attribution key in half: `(strategy_id, strategy_version)` is the pair
    /// the leaderboard attributes realized P&L by, and the echo recorded only
    /// the first element. Both are also stored as their own columns — the echo
    /// exists to say what the CALLER sent, which is what makes a column that
    /// disagrees with it detectable at all.
    #[test]
    fn the_echo_carries_the_whole_attribution_key() {
        let req = OrderRequest {
            strategy_id: Some("soxl-long-only".into()),
            strategy_version: Some(58),
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert_eq!(echo["strategy_id"], "soxl-long-only");
        assert_eq!(echo["strategy_version"], 58);
    }

    /// `(strategy_id, NULL)` is a LEGITIMATE bucket — "attributed to a
    /// strategy, version unrecorded" — never silently folded into version 1
    /// (`risk::request`). The echo records the null so that meaning survives.
    #[test]
    fn a_versionless_attribution_echoes_a_null_version_not_a_one() {
        let req = OrderRequest {
            strategy_id: Some("soxl-long-only".into()),
            strategy_version: None,
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert!(echo.as_object().unwrap().contains_key("strategy_version"));
        assert!(echo["strategy_version"].is_null());
    }

    /// Found by a live A/B: Alpaca refused 47 SOXS entries naming
    /// `take_profit.limit_price` as the offending field, and the audit record
    /// of those submissions did not contain it. A bracket's legs are recorded
    /// together or the record cannot answer why the broker refused the order.
    #[test]
    fn a_bracket_echoes_both_legs_not_just_the_protective_one() {
        let req = OrderRequest {
            order_class: "bracket".into(),
            take_profit: Some(TakeProfit {
                limit_price: "49.58".into(),
            }),
            stop_loss: Some(StopLoss {
                stop_price: "32.89".into(),
                limit_price: None,
            }),
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert_eq!(echo["take_profit"]["limit_price"], "49.58");
        assert_eq!(echo["stop_loss"]["stop_price"], "32.89");
    }

    /// `extended_hours` changes WHICH SESSION the order is routed to, so an
    /// audit record that omits it cannot distinguish an order that sat unfilled
    /// in a thin pre-market book from one that never asked for that session at
    /// all. It is a bool, not an Option: every order states it, and `false` is
    /// a claim ("regular session only"), not an absence.
    #[test]
    fn the_echo_states_which_session_the_order_asked_for() {
        let req = OrderRequest {
            extended_hours: true,
            ..Default::default()
        };
        let echo = serde_json::to_value(RequestEcho::from(&req)).unwrap();
        assert_eq!(echo["extended_hours"], true);

        let echo = serde_json::to_value(RequestEcho::from(&OrderRequest::default())).unwrap();
        assert_eq!(echo["extended_hours"], false);
    }

    /// A level that will not parse is dropped rather than stored: the sweep
    /// would otherwise try to place a nonsense stop, and storing garbage is
    /// worse than storing nothing.
    #[test]
    fn an_unparseable_level_is_dropped_not_stored() {
        let req = OrderRequest {
            stop_loss: Some(StopLoss {
                stop_price: "not-a-number".into(),
                limit_price: None,
            }),
            ..Default::default()
        };
        assert_eq!(derive_protection(&req), None);
    }
}
