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
    /// The least time between two passes, whatever mutated in between: a
    /// burst of order events cannot turn this read into a stream of paced
    /// broker calls competing with placements.
    pub min_interval: Duration,
}

impl ProtectionViewConfig {
    /// `POSITION_PROTECTION_CACHE_TTL_MS` (default 5000, capped at 10000),
    /// `POSITION_PROTECTION_MAX_SYMBOL_READS` (default 8),
    /// `PROTECTION_ALARM_GRACE_SECS` (default 90: one sweep interval plus
    /// slack, so a stop the sweep is about to place is not an alarm),
    /// `POSITION_PROTECTION_MIN_INTERVAL_MS` (default 5000, capped at 10000).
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
            min_interval: Duration::from_millis(
                common::config::env_parse("POSITION_PROTECTION_MIN_INTERVAL_MS", 5_000u64)
                    .min(10_000),
            ),
        }
    }
}

struct CacheEntry {
    /// When the pass finished.
    at: Instant,
    /// The mutation generation when it began.
    generation: u64,
    /// A failure is kept too, so a failing broker is not re-asked per caller.
    result: Result<Arc<serde_json::Value>, Failure>,
}

/// What to do with a request, given the last pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Serve {
    /// Reuse the last pass; `stale` when it may predate what the caller
    /// wants to see (a mutation since, or a `fresh` ask inside the interval).
    Cached {
        stale: bool,
    },
    Compute,
}

/// `last`: the last pass's age and starting generation. A plain read reuses
/// a pass inside the TTL that no mutation overtook. A `fresh` read (the
/// trading screen, after an order event: a fill moves positions without a
/// mutation) skips the TTL. Neither starts a pass inside `min_interval` of
/// the last; it gets that pass, marked stale, and asks again later.
pub fn decide(
    last: Option<(Duration, u64)>,
    generation: u64,
    fresh: bool,
    ttl: Duration,
    min_interval: Duration,
) -> Serve {
    let Some((age, g)) = last else {
        return Serve::Compute;
    };
    if !fresh && g == generation && age < ttl {
        Serve::Cached { stale: false }
    } else if age < min_interval {
        Serve::Cached { stale: true }
    } else {
        Serve::Compute
    }
}

/// Single-flight: one pass at a time, and its answer served to every caller
/// within the TTL while no broker mutation has happened since it began
/// (`TradingClient::mutation_generation`, the open-orders cache's rule),
/// and never more than one pass per `min_interval`.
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
    /// Strategies of the rows that filled: an entry that never filled asked
    /// for nothing on this position.
    pub strategy_ids: Vec<String>,
    /// Filled quantity of the entries that settled inside the arming grace:
    /// only that much may still be waiting for its stop.
    pub recent_qty: Decimal,
    /// Some entry on this side is still filling.
    pub pending: bool,
    /// Broker ids of the post-fill stops core-api recorded for these rows.
    pub recorded_stop_ids: Vec<String>,
}

/// The un-retired protection rows for `ids`, per (instrument, side).
pub async fn open_obligations(
    pool: &PgPool,
    ids: &[String],
    alarm_grace: Duration,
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
                array_remove(array_agg(DISTINCT s.strategy_id) FILTER (WHERE o.filled_qty > 0), NULL)
                    AS strategy_ids,
                coalesce(sum(o.filled_qty) FILTER (WHERE o.status = ANY($2) AND o.filled_qty > 0
                    AND o.updated_at > now() - make_interval(secs => $3)), 0) AS recent_qty,
                bool_or(NOT (o.status = ANY($2)) AND o.filled_qty > 0) AS pending,
                array_remove(array_agg(DISTINCT s.protective_order_id)
                    FILTER (WHERE o.filled_qty > 0), NULL) AS recorded_stop_ids
           FROM order_submissions s
           JOIN oms_orders o ON o.order_id = s.client_order_id
          WHERE s.protective_stop_px IS NOT NULL
            AND s.protection_retired_at IS NULL
            AND s.instrument_id = ANY($1)
          GROUP BY s.instrument_id, s.side
         -- An entry that never filled is never retired (the sweep retires
         -- settled rows only), and it guards nothing: it must not take a
         -- read slot or lend its strategy to someone else's alarm.
         HAVING bool_or(o.filled_qty > 0)",
    )
    .bind(ids)
    .bind(&terminal)
    .bind(alarm_grace.as_secs_f64())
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
            recent_qty: r.get("recent_qty"),
            pending: r.get::<Option<bool>, _>("pending").unwrap_or(false),
            recorded_stop_ids: r.get("recorded_stop_ids"),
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
    let _ = alarm_grace; // applied in SQL: `Obligation::recent_qty`
    let stops = plan::live_stops(orders, entry_side).unwrap_or_default();
    // A bracket entry that has not completely filled holds its stop leg
    // dormant: `held`, like an active one, but it will not trigger. The
    // sweep's predicate counts it (BACKLOG F-20); this view does not.
    let dormant = dormant_leg_qty(orders, entry_side);
    let covered: Decimal =
        (stops.iter().map(|s| s.remaining_qty).sum::<Decimal>() - dormant).max(Decimal::ZERO);
    let magnitude = qty.abs();
    let scale = (Decimal::ONE_HUNDRED - tolerance_pct) / Decimal::ONE_HUNDRED;
    let mut status = if covered > Decimal::ZERO && covered >= magnitude * scale {
        "protected"
    } else if covered > Decimal::ZERO {
        "partial"
    } else {
        "unprotected"
    };
    let mut reason = None;
    if dormant > Decimal::ZERO && status != "protected" {
        reason = Some(
            "a bracket entry is still filling: its stop leg is not active until the entry fills",
        );
    }
    let mut alarm = false;
    if let Some(o) = obligation {
        if status != "protected" {
            // Only what was asked must be covered: a bot's 10 behind a
            // manual 5 with no stop is not the bot's alarm.
            let asked = magnitude.min(o.requested_qty);
            if !o.any_settled && o.pending {
                status = "pending";
            } else if covered >= asked * scale {
                // Partly covered, but all that was asked is.
            } else if covered >= (asked - o.recent_qty).max(Decimal::ZERO) * scale {
                // The shortfall is no more than what settled inside the
                // grace: its stop may still be placing. An older uncovered
                // quantity is not hidden behind a new fill.
                status = "arming";
            } else if o
                .recorded_stop_ids
                .iter()
                .any(|id| plan::recorded_stop_in(orders, id).is_none())
            {
                // A stop core-api placed is not among the newest orders read
                // (500 per symbol): it may still be live. The sweep looks it
                // up by id; this view cannot afford to.
                status = "unknown";
                reason = Some(
                    "a recorded stop is older than the orders read, so it could not be confirmed",
                );
            } else {
                alarm = true;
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
        reason,
        ..base
    }
}

/// The stop quantity held dormant by bracket/OTO entries on `entry_side`
/// that have not completely filled: Alpaca keeps both legs `held` until the
/// parent fills. Legs and parents are top-level in the `status=all` list but
/// carry no link to each other, so this is bounded both ways: no more than
/// the `held` multi-leg stops on the reducing side, and no more than those
/// unfilled parents' full quantity (each leg carries its parent's).
pub fn dormant_leg_qty(orders: &[Box<serde_json::value::RawValue>], entry_side: &str) -> Decimal {
    #[derive(serde::Deserialize)]
    struct Shape {
        #[serde(default)]
        side: String,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        r#type: String,
        #[serde(default)]
        qty: Option<String>,
        #[serde(default)]
        filled_qty: Option<String>,
        #[serde(default)]
        order_class: Option<String>,
    }
    let reducing = match entry_side {
        "buy" => "sell",
        "sell" => "buy",
        _ => return Decimal::ZERO,
    };
    let dec = |v: &Option<String>| {
        v.as_deref()
            .and_then(|q| Decimal::from_str_exact(q.trim()).ok())
            .unwrap_or(Decimal::ZERO)
    };
    let mut held_legs = Decimal::ZERO;
    let mut unfilled_parents = Decimal::ZERO;
    for o in orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<Shape>(raw.get()).ok())
    {
        if !matches!(o.order_class.as_deref(), Some("bracket" | "oto" | "otoco")) {
            continue;
        }
        let status = o.status.as_deref();
        if o.side == reducing && status == Some("held") && plan::is_stop_shaped(&o.r#type) {
            held_legs += (dec(&o.qty) - dec(&o.filled_qty)).max(Decimal::ZERO);
        } else if o.side == entry_side
            && status != Some("held")
            && crate::submit::alpaca::is_live_order_status(status)
        {
            unfilled_parents += dec(&o.qty);
        }
    }
    held_legs.min(unfilled_parents)
}

/// A failed pass: the status and a fixed message, never the cause's text
/// (that is logged where it happens).
type Failure = (StatusCode, &'static str);

#[derive(Debug, Default, serde::Deserialize)]
pub struct ProtectionQuery {
    /// `1`: skip the TTL (the trading screen after an order event).
    #[serde(default)]
    pub fresh: Option<String>,
}

fn respond(
    result: &Result<Arc<serde_json::Value>, Failure>,
    stale: bool,
) -> axum::response::Response {
    match result {
        Ok(body) => {
            let mut body = (**body).clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("stale".into(), serde_json::Value::Bool(stale));
            }
            Json(body).into_response()
        }
        Err((status, message)) => {
            (*status, Json(serde_json::json!({ "error": message }))).into_response()
        }
    }
}

pub async fn position_protection(
    State(st): State<SubmitState>,
    Extension(cache): Extension<Arc<ProtectionCache>>,
    axum::extract::Query(q): axum::extract::Query<ProtectionQuery>,
) -> axum::response::Response {
    let fresh = matches!(q.fresh.as_deref(), Some("1" | "true"));
    let mut slot = cache.slot.lock().await;
    let generation = st.client.mutation_generation();
    let last = slot.as_ref().map(|e| (e.at.elapsed(), e.generation));
    if let (Serve::Cached { stale }, Some(e)) = (
        decide(
            last,
            generation,
            fresh,
            cache.cfg.ttl,
            cache.cfg.min_interval,
        ),
        slot.as_ref(),
    ) {
        return respond(&e.result, stale);
    }
    let result = compute(&st, &cache.cfg).await.map(Arc::new);
    // A mutation during the pass may not be reflected in it.
    let stale = st.client.mutation_generation() != generation;
    let response = respond(&result, stale);
    *slot = Some(CacheEntry {
        at: Instant::now(),
        generation,
        result,
    });
    response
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
    let obligations = open_obligations(&st.pool, &ids, cfg.alarm_grace)
        .await
        .map_err(|e| {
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

    /// `recent`: the filled quantity that settled inside the grace.
    fn ob(
        strategy: Option<&str>,
        requested: &str,
        recent: &str,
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
            recent_qty: d(recent),
            pending,
            recorded_stop_ids: vec![],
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
            Some(&ob(Some("mom-1"), "0.5", "0", true, false)),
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
        let r = run("10", &[], Some(&ob(None, "10", "0", true, false)));
        assert!(r.alarm);
        assert_eq!(r.requested.unwrap().by, "manual");
    }

    /// The 2026-08-21 SOXL shape: a bracket's stop leg is `held`.
    #[test]
    fn a_held_stop_leg_is_protection() {
        let r = run(
            "10",
            &[stop("sell", "10", "held", "stop")],
            Some(&ob(None, "10", "0", true, false)),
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
            let r = run("10", &[o], Some(&ob(None, "10", "0", true, false)));
            assert_eq!((r.status, r.alarm), ("unprotected", true));
        }
    }

    #[test]
    fn partial_coverage_and_shorts_and_tolerance() {
        let r = run(
            "10",
            &[stop("sell", "4", "new", "stop")],
            Some(&ob(None, "10", "0", true, false)),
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
            Some(&ob(Some("b"), "1", "0", true, false)),
        );
        assert_eq!((r.status, r.alarm), ("protected", false));
    }

    #[test]
    fn arming_and_pending_are_not_alarms() {
        let r = run("1", &[], Some(&ob(Some("b"), "1", "1", true, false)));
        assert_eq!((r.status, r.alarm), ("arming", false));
        let r = run("1", &[], Some(&ob(Some("b"), "0", "0", false, true)));
        assert_eq!((r.status, r.alarm), ("pending", false));
        assert!(r.requested.unwrap().pending);
    }

    /// Only what was asked must be covered.
    #[test]
    fn a_covered_bot_entry_behind_an_unasked_manual_one_is_no_alarm() {
        let r = run(
            "15",
            &[stop("sell", "10", "new", "stop")],
            Some(&ob(Some("b"), "10", "0", true, false)),
        );
        assert_eq!((r.status, r.alarm), ("partial", false));
    }

    #[test]
    fn an_unread_symbol_is_unknown_never_protected() {
        let r = classify(
            "X",
            d("1"),
            None,
            Some(&ob(Some("b"), "1", "0", true, false)),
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

    fn order(side: &str, qty: &str, status: &str, ty: &str, class: &str) -> Box<RawValue> {
        raw(
            serde_json::json!({"id": format!("{side}-{status}-{ty}"), "side": side, "qty": qty,
            "filled_qty": "0", "status": status, "type": ty, "order_class": class,
            "stop_price": "28"}),
        )
    }

    /// A bracket entry 40/100 filled: its 100-share stop leg is `held` but
    /// dormant until the entry fills, so it covers nothing yet.
    #[test]
    fn a_dormant_bracket_leg_is_not_protection() {
        let orders = [
            order("buy", "100", "partially_filled", "limit", "bracket"),
            order("sell", "100", "held", "stop", "bracket"),
        ];
        let r = run("40", &orders, Some(&ob(None, "0", "0", false, true)));
        assert_eq!((r.status, r.alarm), ("pending", false));
        let r = run("40", &orders, None);
        assert_eq!(r.status, "unprotected");
        assert!(r.reason.unwrap().contains("still filling"));
        // A manual long beside a resting bracket entry: the entry's leg
        // does not cover the position that is already there.
        let resting = [
            order("buy", "10", "new", "limit", "bracket"),
            order("sell", "10", "held", "stop", "bracket"),
        ];
        assert_eq!(run("10", &resting, None).status, "unprotected");
    }

    #[test]
    fn a_filled_brackets_held_leg_still_counts() {
        let orders = [
            order("buy", "10", "filled", "limit", "bracket"),
            order("sell", "10", "held", "stop", "bracket"),
        ];
        assert_eq!(run("10", &orders, None).status, "protected");
        // One filled bracket protecting 10, one resting for 10 more: only
        // the resting one's leg is discounted.
        let orders = [
            order("buy", "10", "filled", "limit", "bracket"),
            order("sell", "10", "held", "stop", "bracket"),
            order("buy", "10", "new", "limit", "bracket"),
            order("sell", "10", "held", "stop", "bracket"),
        ];
        let r = run("10", &orders, None);
        assert_eq!(
            (r.status, r.covered_qty.as_deref()),
            ("protected", Some("10"))
        );
    }

    /// A new small fill does not hide an older uncovered quantity.
    #[test]
    fn the_grace_covers_only_what_settled_inside_it() {
        // 1 settled long ago and 1 just now, nothing covered: the old 1 is
        // uncovered whatever just settled.
        let r = run("2", &[], Some(&ob(Some("b"), "2", "1", true, false)));
        assert_eq!((r.status, r.alarm), ("unprotected", true));
        // The old 1 covered: the shortfall is the new 1, still arming.
        let r = run(
            "2",
            &[stop("sell", "1", "new", "stop")],
            Some(&ob(Some("b"), "2", "1", true, false)),
        );
        assert_eq!((r.status, r.alarm), ("arming", false));
    }

    #[test]
    fn a_recorded_stop_beyond_the_page_is_unknown_not_an_alarm() {
        let mut o = ob(Some("b"), "1", "0", true, false);
        o.recorded_stop_ids = vec!["old-stop".into()];
        let r = run("1", &[], Some(&o));
        assert_eq!((r.status, r.alarm), ("unknown", false));
        // In the page and dead: the alarm stands.
        let dead = raw(
            serde_json::json!({"id": "old-stop", "side": "sell", "qty": "1",
            "filled_qty": "0", "status": "canceled", "type": "stop"}),
        );
        let r = run("1", &[dead], Some(&o));
        assert_eq!((r.status, r.alarm), ("unprotected", true));
    }

    #[test]
    fn passes_are_reused_within_the_ttl_and_never_closer_than_the_interval() {
        let (ttl, min) = (Duration::from_secs(5), Duration::from_secs(5));
        let s = Duration::from_secs;
        assert_eq!(decide(None, 1, false, ttl, min), Serve::Compute);
        assert_eq!(
            decide(Some((s(1), 1)), 1, false, ttl, min),
            Serve::Cached { stale: false }
        );
        // A mutation since: inside the interval it is reused, marked stale.
        assert_eq!(
            decide(Some((s(1), 1)), 2, false, ttl, min),
            Serve::Cached { stale: true }
        );
        assert_eq!(decide(Some((s(6), 1)), 2, false, ttl, min), Serve::Compute);
        // A fresh ask skips the TTL but not the interval.
        assert_eq!(
            decide(Some((s(1), 1)), 1, true, ttl, min),
            Serve::Cached { stale: true }
        );
        assert_eq!(decide(Some((s(6), 1)), 1, true, ttl, min), Serve::Compute);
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
