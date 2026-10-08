//! `GET /positions/protection` (gap #1): for every broker position, whether
//! live broker-held stops cover it, and whether a platform order on that side
//! asked for one.
//!
//! The coverage predicate is the protective sweep's own
//! (`plan::live_stops`, which `covered_qty` sums), read the way the sweep
//! reads it: per symbol, `status=all` (`list_live_orders_for_symbol`), never
//! the `status=open` list, because Alpaca's `open` filter drops a bracket's
//! `held` stop leg and every equity bracket would read naked.
//!
//! Who asked: the un-retired protection rows in `order_submissions` (any
//! order carrying a stop level: a bot's post-fill stop, a manual bracket or
//! post-fill stop from the ticket), on the position's own side only (an
//! opposite-side row, such as an F-18 crypto sell, never counts). Bot vs
//! manual is `strategy_id`, which is attribution, not identity.
//!
//! An alarm needs a request: a manual position with no stop is normal and
//! reads "No stop", never an alarm. A request whose stop may still be placing
//! (`arming`, inside the grace window) or whose entry is still filling
//! (`pending`) is not an alarm yet.
//!
//! Reads, in order: positions, the obligations, each symbol's orders (capped,
//! requested positions first), then positions AGAIN, judged against the
//! second read (#79: orders before the position they are judged against).
//! Every read is paced and shares the order path's budget, so the answer is
//! cached briefly, single-flight, and dropped on any broker mutation.
//!
//! Not checked: whether a stop is already through the market. Equity stops
//! do not trigger outside regular hours, so one resting beyond the touch then
//! still counts here; the sweep's own through-band check is what acts on it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, response::IntoResponse, Extension, Json};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::submit::protect::plan;
use crate::submit::SubmitState;

/// Tunables, read once when the router is built.
#[derive(Debug, Clone)]
pub struct ProtectionViewConfig {
    pub ttl: Duration,
    pub max_symbol_reads: usize,
    pub alarm_grace: Duration,
}

impl ProtectionViewConfig {
    /// `POSITION_PROTECTION_CACHE_TTL_MS` (default 5000, capped at 10000),
    /// `POSITION_PROTECTION_MAX_SYMBOL_READS` (default 8),
    /// `PROTECTION_ALARM_GRACE_SECS` (default 90: one sweep interval plus
    /// slack, so a stop the sweep is about to place is not an alarm).
    pub fn from_env() -> Self {
        let ttl_ms: u64 = common::config::env_parse("POSITION_PROTECTION_CACHE_TTL_MS", 5_000u64);
        Self {
            ttl: Duration::from_millis(ttl_ms.min(10_000)),
            max_symbol_reads: common::config::env_parse(
                "POSITION_PROTECTION_MAX_SYMBOL_READS",
                8usize,
            ),
            alarm_grace: Duration::from_secs(common::config::env_parse(
                "PROTECTION_ALARM_GRACE_SECS",
                90u64,
            )),
        }
    }
}

struct CacheEntry {
    at: Instant,
    generation: u64,
    body: Arc<serde_json::Value>,
}

/// Single-flight: one pass at a time, and its answer served to every caller
/// within the TTL while no broker mutation has happened since it began
/// (`TradingClient::mutation_generation`, the open-orders cache's rule).
pub struct ProtectionCache {
    cfg: ProtectionViewConfig,
    slot: tokio::sync::Mutex<Option<CacheEntry>>,
}

impl ProtectionCache {
    pub fn new(cfg: ProtectionViewConfig) -> Self {
        Self {
            cfg,
            slot: tokio::sync::Mutex::new(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Obligation {
    pub instrument_id: String,
    /// `order_submissions.side`: 1 buy, 2 sell.
    pub side: i16,
    pub any_settled: bool,
    pub requested_qty: Decimal,
    pub stop_px: Option<Decimal>,
    pub strategy_ids: Vec<String>,
    /// Since the newest settled entry's last update.
    pub settled_age_secs: Option<i64>,
    /// Some entry on this side is still filling.
    pub pending: bool,
}

/// The un-retired protection rows for `ids`, per (instrument, side).
pub async fn open_obligations(
    pool: &PgPool,
    ids: &[String],
) -> Result<Vec<Obligation>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let terminal = crate::submit::protect::db::terminal_codes();
    let rows = sqlx::query(
        "SELECT s.instrument_id, s.side,
                bool_or(o.status = ANY($2) AND o.filled_qty > 0) AS any_settled,
                coalesce(sum(o.filled_qty) FILTER (WHERE o.status = ANY($2) AND o.filled_qty > 0), 0)
                    AS requested_qty,
                (array_agg(s.protective_stop_px ORDER BY s.ts_submitted DESC, s.client_order_id DESC)
                    FILTER (WHERE o.status = ANY($2) AND o.filled_qty > 0))[1] AS stop_px,
                array_remove(array_agg(DISTINCT s.strategy_id), NULL) AS strategy_ids,
                EXTRACT(EPOCH FROM now() - max(o.updated_at)
                    FILTER (WHERE o.status = ANY($2) AND o.filled_qty > 0))::bigint AS settled_age_secs,
                bool_or(NOT (o.status = ANY($2)) AND o.filled_qty > 0) AS pending
           FROM order_submissions s
           JOIN oms_orders o ON o.order_id = s.client_order_id
          WHERE s.protective_stop_px IS NOT NULL
            AND s.protection_retired_at IS NULL
            AND s.instrument_id = ANY($1)
          GROUP BY s.instrument_id, s.side",
    )
    .bind(ids)
    .bind(&terminal)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Obligation {
            instrument_id: r.get("instrument_id"),
            side: r.get("side"),
            any_settled: r.get::<Option<bool>, _>("any_settled").unwrap_or(false),
            requested_qty: r.get("requested_qty"),
            stop_px: r.get("stop_px"),
            strategy_ids: r.get("strategy_ids"),
            settled_age_secs: r.get("settled_age_secs"),
            pending: r.get::<Option<bool>, _>("pending").unwrap_or(false),
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StopView {
    pub id: Option<String>,
    pub stop_price: Option<String>,
    pub qty: String,
    pub order_type: String,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestedView {
    /// `bot` when any row on this side named a strategy.
    pub by: &'static str,
    pub strategy_ids: Vec<String>,
    pub stop_px: Option<String>,
    pub requested_qty: String,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PositionProtection {
    pub instrument_id: String,
    pub qty: String,
    /// `protected` | `partial` | `unprotected` | `arming` | `pending` |
    /// `unknown`.
    pub status: &'static str,
    pub covered_qty: Option<String>,
    pub uncovered_qty: Option<String>,
    pub stops: Vec<StopView>,
    pub requested: Option<RequestedView>,
    pub alarm: bool,
    /// Fixed copy only; broker error text is logged, never returned.
    pub reason: Option<&'static str>,
}

/// Classify one position from its broker orders (`None`: the read failed or
/// was not made) and its same-side obligation.
pub fn classify(
    instrument_id: &str,
    qty: Decimal,
    orders: Option<&[Box<serde_json::value::RawValue>]>,
    obligation: Option<&Obligation>,
    tolerance_pct: Decimal,
    alarm_grace: Duration,
    reason_if_unread: &'static str,
) -> PositionProtection {
    let entry_side = if qty.is_sign_negative() {
        "sell"
    } else {
        "buy"
    };
    let requested = obligation.map(|o| RequestedView {
        by: if o.strategy_ids.is_empty() {
            "manual"
        } else {
            "bot"
        },
        strategy_ids: o.strategy_ids.clone(),
        stop_px: o.stop_px.map(|p| p.to_string()),
        requested_qty: o.requested_qty.to_string(),
        pending: o.pending && !o.any_settled,
    });
    let base = PositionProtection {
        instrument_id: instrument_id.to_string(),
        qty: qty.to_string(),
        status: "unknown",
        covered_qty: None,
        uncovered_qty: None,
        stops: Vec::new(),
        requested,
        alarm: false,
        reason: None,
    };
    let Some(orders) = orders else {
        return PositionProtection {
            reason: Some(reason_if_unread),
            ..base
        };
    };
    let stops = plan::live_stops(orders, entry_side).unwrap_or_default();
    let covered: Decimal = stops.iter().map(|s| s.remaining_qty).sum();
    let magnitude = qty.abs();
    let scale = (Decimal::ONE_HUNDRED - tolerance_pct) / Decimal::ONE_HUNDRED;
    let mut status = if covered > Decimal::ZERO && covered >= magnitude * scale {
        "protected"
    } else if covered > Decimal::ZERO {
        "partial"
    } else {
        "unprotected"
    };
    let mut alarm = false;
    if let Some(o) = obligation {
        if status != "protected" {
            if !o.any_settled && o.pending {
                status = "pending";
            } else if o
                .settled_age_secs
                .is_some_and(|a| a >= 0 && (a as u64) < alarm_grace.as_secs())
            {
                status = "arming";
            } else {
                // Only what was asked must be covered: a bot's 10 behind a
                // manual 5 with no stop is not the bot's alarm.
                let needed = magnitude.min(o.requested_qty) * scale;
                alarm = covered < needed;
            }
        }
    }
    PositionProtection {
        status,
        covered_qty: Some(covered.to_string()),
        uncovered_qty: Some((magnitude - covered).max(Decimal::ZERO).to_string()),
        stops: stops
            .into_iter()
            .map(|s| StopView {
                id: s.id,
                stop_price: s.stop_price.map(|p| p.to_string()),
                qty: s.remaining_qty.to_string(),
                order_type: s.order_type,
                status: s.status,
            })
            .collect(),
        alarm,
        ..base
    }
}

/// A failed pass: the status and a fixed message, never the cause's text
/// (that is logged where it happens).
type Failure = (StatusCode, &'static str);

pub async fn position_protection(
    State(st): State<SubmitState>,
    Extension(cache): Extension<Arc<ProtectionCache>>,
) -> axum::response::Response {
    let mut slot = cache.slot.lock().await;
    let generation = st.client.mutation_generation();
    if let Some(e) = slot.as_ref() {
        if e.generation == generation && e.at.elapsed() < cache.cfg.ttl {
            return Json((*e.body).clone()).into_response();
        }
    }
    match compute(&st, &cache.cfg).await {
        Ok(body) => {
            // Never store a pass a broker mutation overtook.
            if st.client.mutation_generation() == generation {
                *slot = Some(CacheEntry {
                    at: Instant::now(),
                    generation,
                    body: Arc::new(body.clone()),
                });
            }
            Json(body).into_response()
        }
        Err((status, message)) => {
            (status, Json(serde_json::json!({ "error": message }))).into_response()
        }
    }
}

struct Resolved {
    instrument_id: String,
    venue_symbol: String,
    qty: Decimal,
}

async fn compute(
    st: &SubmitState,
    cfg: &ProtectionViewConfig,
) -> Result<serde_json::Value, Failure> {
    let checked_at_ns = common::time::now_unix_ns();
    let tolerance = plan::coverage_tolerance_pct_from_env();

    let first = st.client.list_positions().await.map_err(|e| {
        tracing::warn!(error = %e, "position protection: list_positions failed");
        (StatusCode::BAD_GATEWAY, "list_positions failed")
    })?;
    let mut unchecked: Vec<serde_json::Value> = Vec::new();
    let mut resolved: Vec<Resolved> = Vec::new();
    for p in &first {
        let qty = Decimal::from_str_exact(p.qty.trim()).ok();
        if qty.is_some_and(|q| q.is_zero()) {
            continue;
        }
        let id = st
            .registry
            .resolve_broker("alpaca", &p.symbol, p.asset_class.as_deref());
        let venue = id
            .as_ref()
            .and_then(|i| st.registry.instrument(i))
            .and_then(|inst| {
                inst.venues
                    .get("alpaca")
                    .map(crate::submit::cancel_scope::cancel_scope_symbol)
            });
        match (id, venue, qty) {
            (Some(instrument_id), Some(venue_symbol), Some(qty)) => resolved.push(Resolved {
                instrument_id: instrument_id.into_owned(),
                venue_symbol,
                qty,
            }),
            _ => unchecked.push(serde_json::json!({
                "broker_symbol": p.symbol,
                "qty": p.qty,
                "reason": "not mapped to a registry instrument",
            })),
        }
    }

    let ids: Vec<String> = resolved.iter().map(|r| r.instrument_id.clone()).collect();
    let obligations = open_obligations(&st.pool, &ids).await.map_err(|e| {
        tracing::error!(error = %e, "position protection: obligations query failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "protection obligations unavailable",
        )
    })?;
    let same_side = |r: &Resolved| {
        let code = if r.qty.is_sign_negative() { 2 } else { 1 };
        obligations
            .iter()
            .find(|o| o.instrument_id == r.instrument_id && o.side == code)
            .cloned()
    };

    // Requested positions first, so the cap never skips the ones that can
    // alarm.
    resolved.sort_by_key(|r| (same_side(r).is_none(), r.instrument_id.clone()));
    let mut orders: Vec<Option<Vec<Box<serde_json::value::RawValue>>>> = Vec::new();
    let mut reasons: Vec<&'static str> = Vec::new();
    for (i, r) in resolved.iter().enumerate() {
        if i >= cfg.max_symbol_reads {
            orders.push(None);
            reasons.push("not checked: too many positions to read at once");
            continue;
        }
        metrics::counter!("position_protection_broker_reads_total").increment(1);
        match st.client.list_live_orders_for_symbol(&r.venue_symbol).await {
            Ok(o) => {
                orders.push(Some(o));
                reasons.push("");
            }
            Err(e) => {
                tracing::warn!(error = %e, instrument_id = %r.instrument_id, "position protection: order read failed");
                orders.push(None);
                reasons.push("the broker's orders for it could not be read");
            }
        }
    }

    // Orders first, then the position they are judged against (#79).
    let second = st.client.list_positions().await.map_err(|e| {
        tracing::warn!(error = %e, "position protection: second list_positions failed");
        (StatusCode::BAD_GATEWAY, "list_positions failed")
    })?;
    let mut positions: Vec<PositionProtection> = Vec::new();
    for ((r, o), reason) in resolved.iter().zip(orders.iter()).zip(reasons) {
        let now_qty = second
            .iter()
            .find(|p| {
                st.registry
                    .resolve_broker("alpaca", &p.symbol, p.asset_class.as_deref())
                    .as_deref()
                    == Some(r.instrument_id.as_str())
            })
            .and_then(|p| Decimal::from_str_exact(p.qty.trim()).ok());
        let Some(q) = now_qty.filter(|q| !q.is_zero()) else {
            // Closed between the reads: nothing to guard.
            continue;
        };
        if q.is_sign_negative() != r.qty.is_sign_negative() {
            let mut row = classify(
                &r.instrument_id,
                q,
                None,
                None,
                tolerance,
                cfg.alarm_grace,
                "",
            );
            row.reason = Some("the position flipped side while it was being read");
            positions.push(row);
            continue;
        }
        positions.push(classify(
            &r.instrument_id,
            q,
            o.as_deref(),
            same_side(r).as_ref(),
            tolerance,
            cfg.alarm_grace,
            reason,
        ));
    }
    positions.sort_by(|a, b| a.instrument_id.cmp(&b.instrument_id));

    Ok(serde_json::json!({
        "scope": "account",
        "checked_at_ns": checked_at_ns,
        "tolerance_pct": tolerance.to_string(),
        "unchecked": unchecked,
        "positions": positions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    fn raw(v: serde_json::Value) -> Box<RawValue> {
        RawValue::from_string(v.to_string()).unwrap()
    }

    fn stop(side: &str, qty: &str, status: &str, ty: &str) -> Box<RawValue> {
        raw(
            serde_json::json!({"id": "o1", "side": side, "qty": qty, "filled_qty": "0", "status": status, "type": ty, "stop_price": "114.15"}),
        )
    }

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    fn ob(
        strategy: Option<&str>,
        requested: &str,
        age: Option<i64>,
        settled: bool,
        pending: bool,
    ) -> Obligation {
        Obligation {
            instrument_id: "BTC-USD.X".into(),
            side: 1,
            any_settled: settled,
            requested_qty: d(requested),
            stop_px: Some(d("60000")),
            strategy_ids: strategy.map(|s| vec![s.to_string()]).unwrap_or_default(),
            settled_age_secs: age,
            pending,
        }
    }

    const TOL: Decimal = Decimal::ONE;
    const GRACE: Duration = Duration::from_secs(90);

    fn run(qty: &str, orders: &[Box<RawValue>], o: Option<&Obligation>) -> PositionProtection {
        classify("BTC-USD.X", d(qty), Some(orders), o, TOL, GRACE, "")
    }

    #[test]
    fn a_settled_bot_request_with_no_stop_is_an_alarm() {
        let r = run(
            "0.5",
            &[],
            Some(&ob(Some("mom-1"), "0.5", Some(600), true, false)),
        );
        assert_eq!((r.status, r.alarm), ("unprotected", true));
        assert_eq!(r.requested.unwrap().by, "bot");
    }

    #[test]
    fn a_manual_position_with_no_request_is_not_an_alarm() {
        let r = run("10", &[], None);
        assert_eq!((r.status, r.alarm), ("unprotected", false));
        assert!(r.requested.is_none());
    }

    #[test]
    fn a_manual_bracket_whose_stop_is_gone_alarms_as_manual() {
        let r = run("10", &[], Some(&ob(None, "10", Some(600), true, false)));
        assert!(r.alarm);
        assert_eq!(r.requested.unwrap().by, "manual");
    }

    /// The 2026-08-21 SOXL shape: a bracket's stop leg is `held`.
    #[test]
    fn a_held_stop_leg_is_protection() {
        let r = run(
            "10",
            &[stop("sell", "10", "held", "stop")],
            Some(&ob(None, "10", Some(600), true, false)),
        );
        assert_eq!((r.status, r.alarm), ("protected", false));
        assert_eq!(r.stops[0].stop_price.as_deref(), Some("114.15"));
    }

    #[test]
    fn a_canceled_stop_or_a_reducing_limit_is_not_protection() {
        for o in [
            stop("sell", "10", "canceled", "stop"),
            stop("sell", "10", "new", "limit"),
        ] {
            let r = run("10", &[o], Some(&ob(None, "10", Some(600), true, false)));
            assert_eq!((r.status, r.alarm), ("unprotected", true));
        }
    }

    #[test]
    fn partial_coverage_and_shorts_and_tolerance() {
        let r = run(
            "10",
            &[stop("sell", "4", "new", "stop")],
            Some(&ob(None, "10", Some(600), true, false)),
        );
        assert_eq!(
            (r.status, r.alarm, r.uncovered_qty.as_deref()),
            ("partial", true, Some("6"))
        );
        // A short is covered only by buy stops.
        let r = run("-5", &[stop("sell", "5", "new", "stop")], None);
        assert_eq!(r.status, "unprotected");
        let r = run("-5", &[stop("buy", "5", "new", "stop")], None);
        assert_eq!(r.status, "protected");
        // A fee-shaved crypto stop within 1% is protected.
        let r = run(
            "1.0000",
            &[stop("sell", "0.9975", "new", "stop")],
            Some(&ob(Some("b"), "1", Some(600), true, false)),
        );
        assert_eq!((r.status, r.alarm), ("protected", false));
    }

    #[test]
    fn arming_and_pending_are_not_alarms() {
        let r = run("1", &[], Some(&ob(Some("b"), "1", Some(10), true, false)));
        assert_eq!((r.status, r.alarm), ("arming", false));
        let r = run("1", &[], Some(&ob(Some("b"), "0", None, false, true)));
        assert_eq!((r.status, r.alarm), ("pending", false));
        assert!(r.requested.unwrap().pending);
    }

    /// Only what was asked must be covered.
    #[test]
    fn a_covered_bot_entry_behind_an_unasked_manual_one_is_no_alarm() {
        let r = run(
            "15",
            &[stop("sell", "10", "new", "stop")],
            Some(&ob(Some("b"), "10", Some(600), true, false)),
        );
        assert_eq!((r.status, r.alarm), ("partial", false));
    }

    #[test]
    fn an_unread_symbol_is_unknown_never_protected() {
        let r = classify(
            "X",
            d("1"),
            None,
            Some(&ob(Some("b"), "1", Some(600), true, false)),
            TOL,
            GRACE,
            "the broker's orders for it could not be read",
        );
        assert_eq!((r.status, r.alarm), ("unknown", false));
        assert_eq!(
            r.reason,
            Some("the broker's orders for it could not be read")
        );
    }

    /// The captured TQQQ bracket stop leg (a top-level element of the
    /// `status=all` list), unmodified: `stop_price` arrives as a quoted
    /// decimal, and the leg, canceled, does not count.
    #[test]
    fn the_captured_stop_leg_decodes_and_a_dead_leg_does_not_count() {
        let fixture: Vec<Box<RawValue>> =
            serde_json::from_str(include_str!("../../tests/fixtures/alpaca_orders.json")).unwrap();
        let tqqq: Vec<Box<RawValue>> = fixture
            .into_iter()
            .filter(|r| {
                let v: serde_json::Value = serde_json::from_str(r.get()).unwrap();
                v["symbol"] == "TQQQ" && v["type"] == "stop"
            })
            .collect();
        assert_eq!(tqqq.len(), 1, "the fixture carries the TQQQ stop leg");
        // Dead: not protection.
        let r = run("13", &tqqq, None);
        assert_eq!(r.status, "unprotected");
        // The same leg, live, is: its quoted stop_price decodes.
        let live = raw({
            let mut v: serde_json::Value = serde_json::from_str(tqqq[0].get()).unwrap();
            v["status"] = serde_json::json!("held");
            v
        });
        let r = run("13", &[live], None);
        assert_eq!(r.status, "protected");
        assert_eq!(r.stops[0].stop_price.as_deref(), Some("70.5"));
    }
}
