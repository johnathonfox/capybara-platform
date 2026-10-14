//! Unconfirmed order submissions (gap #11): the `order_submissions` rows
//! whose fate the platform does not know, and an on-demand broker lookup for
//! one of them.
//!
//! A row is written `pending` before the broker is called. It stays
//! `pending` when the call's outcome is unknown (#78: a 5xx or timeout after
//! the broker may have accepted the order, and the lookup that would settle
//! it also failed); reconcile resolves it later against broker truth, or
//! nothing does when reconcile is off. Until now only the browser that sent
//! the order knew, and only while its tab lived.
//!
//! - `GET /orders/submissions[?status=pending,failed&since_secs=&limit=]` or
//!   `?ids=a,b`: pool-only and mounted outside the submission arm, because
//!   the rows outlive `SUBMIT_ENABLED`. Pending rows always sort first, so
//!   recent failures can never push one off the page. Ages come from the
//!   database clock. Account-wide (CLAUDE.md #9).
//! - `GET /orders/submissions/{client_order_id}/broker`: one paced broker
//!   call, human only, on the submission arm. It never writes the row:
//!   resolving rows stays reconcile's job.
//!
//! `settled`: a row younger than [`settle_from_env`] may still be in the
//! send path (write-ahead, paced calls, SDK retries), so it is "still being
//! sent", not "unconfirmed". The same bound makes a broker "no order" answer
//! conclusive: before it, the order may simply not have arrived yet.

use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Extension, Json, Router,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use crate::submit::{client_id, orders, SubmitState};

/// Most ids one `?ids=` read accepts.
pub const MAX_IDS: usize = 20;
const STATUSES: [&str; 2] = ["pending", "failed"];

/// The settle bound: `SUBMISSION_SETTLE_SECS`, strictly parsed (garbage or 0
/// is a boot error), else five paced calls of up to three SDK attempts each
/// at `ALPACA_HTTP_TIMEOUT_SECS` plus backoff: 240s at the 15s default.
pub fn settle_from_env() -> anyhow::Result<Duration> {
    match std::env::var("SUBMISSION_SETTLE_SECS") {
        Ok(raw) if !raw.trim().is_empty() => parse_settle(&raw),
        _ => Ok(Duration::from_secs(default_settle_secs(
            common::config::env_parse(
                "ALPACA_HTTP_TIMEOUT_SECS",
                crate::submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS,
            ),
        ))),
    }
}

fn parse_settle(raw: &str) -> anyhow::Result<Duration> {
    let secs: u64 = raw
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("SUBMISSION_SETTLE_SECS is not a whole number of seconds"))?;
    anyhow::ensure!(secs > 0, "SUBMISSION_SETTLE_SECS must be above 0");
    Ok(Duration::from_secs(secs))
}

pub fn default_settle_secs(http_timeout_secs: u64) -> u64 {
    5 * (3 * http_timeout_secs + 3)
}

/// For the lookup route, built inside `submit::router`, which cannot fail:
/// `main` has already refused a bad value with [`settle_from_env`] before
/// any router is built.
pub fn settle_or_default() -> Duration {
    settle_from_env().unwrap_or_else(|_| Duration::from_secs(default_settle_secs(15)))
}

#[derive(Clone)]
pub struct SubmissionsState {
    pub pool: PgPool,
    pub settle: Duration,
}

pub fn router(st: SubmissionsState) -> Router {
    Router::new()
        .route("/orders/submissions", get(list_submissions))
        .with_state(st)
}

#[derive(Debug, Default, Deserialize)]
pub struct SubmissionsQuery {
    pub status: Option<String>,
    pub ids: Option<String>,
    pub since_secs: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionFilter {
    /// `pending` rows whatever their age; `failed` rows updated within
    /// `since_secs`.
    Statuses {
        statuses: Vec<&'static str>,
        since_secs: i64,
    },
    /// These rows, in any status.
    Ids(Vec<String>),
}

/// Fixed messages only: nothing of the input is echoed.
pub fn parse_filter(q: &SubmissionsQuery) -> Result<SubmissionFilter, &'static str> {
    if let Some(raw) = q.ids.as_deref() {
        let mut ids: Vec<String> = Vec::new();
        for id in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            client_id::validate(id)?;
            if !ids.iter().any(|x| x == id) {
                ids.push(id.to_string());
            }
        }
        if ids.is_empty() {
            return Err("ids must name at least one client_order_id");
        }
        if ids.len() > MAX_IDS {
            return Err("ids accepts at most 20 client_order_ids");
        }
        return Ok(SubmissionFilter::Ids(ids));
    }
    let statuses = match q.status.as_deref() {
        None => STATUSES.to_vec(),
        Some(raw) => {
            let mut out: Vec<&'static str> = Vec::new();
            for s in raw.split(',').map(|s| s.trim().to_ascii_lowercase()) {
                if s.is_empty() {
                    continue;
                }
                let Some(known) = STATUSES.iter().find(|k| **k == s) else {
                    return Err("status accepts pending and failed only (rejected orders: \
                                GET /orders/rejections; placed orders: GET /orders)");
                };
                if !out.contains(known) {
                    out.push(known);
                }
            }
            if out.is_empty() {
                STATUSES.to_vec()
            } else {
                out
            }
        }
    };
    Ok(SubmissionFilter::Statuses {
        statuses,
        since_secs: q.since_secs.unwrap_or(86_400).clamp(60, 604_800),
    })
}

pub fn clamp_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(50).clamp(1, 200)
}

/// One row's columns, decoupled from sqlx so the mapping is unit-testable.
#[derive(Debug, Clone, Default)]
pub struct SubmissionListRow {
    pub client_order_id: String,
    pub instrument_id: String,
    pub side: i16,
    pub status: String,
    pub http_status: Option<i16>,
    pub broker_order_id: Option<String>,
    pub order_type: Option<String>,
    pub qty: Option<String>,
    pub notional: Option<String>,
    pub limit_price: Option<String>,
    pub stop_price: Option<String>,
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub idea_id: Option<String>,
    pub ts_submitted: i64,
    pub updated_ns: i64,
    pub age_ms: i64,
    pub oms_status: Option<i16>,
    pub oms_filled_qty: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubmissionView {
    pub client_order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub http_status: Option<i16>,
    pub broker_order_id: Option<String>,
    pub order_type: Option<String>,
    pub qty: Option<String>,
    pub notional: Option<String>,
    pub limit_price: Option<String>,
    pub stop_price: Option<String>,
    /// `BOT` when the order carried a strategy, else `MANUAL`.
    pub origin: &'static str,
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub idea_id: Option<String>,
    pub ts_submitted_ns: i64,
    pub updated_ns: i64,
    pub age_ms: i64,
    /// Old enough that it is no longer plausibly still being sent.
    pub settled: bool,
    /// The OMS ledger's status for this id: the broker feed recorded it, so
    /// it WAS placed. `None` when the ledger has no row.
    pub oms_status: Option<String>,
    pub oms_filled_qty: Option<String>,
    /// Why a `failed` row is failed: `broker_absent` (the submit path asked
    /// the broker, which holds no order under this id) or `reconcile_absent`
    /// (reconcile did not find it at the broker).
    pub evidence: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubmissionList {
    /// Every row matching the filter, not only this page.
    pub total: i64,
    pub settle_ms: i64,
    pub submissions: Vec<SubmissionView>,
    /// `?ids=` only: requested ids with no row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_ids: Option<Vec<String>>,
}

pub fn evidence(status: &str, http_status: Option<i16>) -> Option<&'static str> {
    match (status, http_status) {
        ("failed", Some(502)) => Some("broker_absent"),
        ("failed", Some(0)) => Some("reconcile_absent"),
        _ => None,
    }
}

pub fn row_to_view(r: SubmissionListRow, settle: Duration) -> SubmissionView {
    let strategy_id = r.strategy_id.filter(|s| !s.is_empty());
    let settle_ms = settle.as_millis() as i64;
    SubmissionView {
        evidence: evidence(&r.status, r.http_status),
        origin: if strategy_id.is_some() {
            "BOT"
        } else {
            "MANUAL"
        },
        strategy_version: r.strategy_version.filter(|_| strategy_id.is_some()),
        strategy_id,
        side: orders::side_name(r.side),
        settled: r.age_ms >= settle_ms,
        oms_status: r.oms_status.map(orders::status_name),
        oms_filled_qty: r.oms_filled_qty.map(|d| d.to_string()),
        client_order_id: r.client_order_id,
        instrument_id: r.instrument_id,
        status: r.status,
        http_status: r.http_status,
        broker_order_id: r.broker_order_id.filter(|s| !s.is_empty()),
        order_type: r.order_type,
        qty: r.qty,
        notional: r.notional,
        limit_price: r.limit_price,
        stop_price: r.stop_price,
        idea_id: r.idea_id.filter(|s| !s.is_empty()),
        ts_submitted_ns: r.ts_submitted,
        updated_ns: r.updated_ns,
        age_ms: r.age_ms,
    }
}

const COLUMNS: &str = "s.client_order_id, s.instrument_id, s.side, s.status, s.http_status, \
     s.broker_order_id, s.request->>'order_type' AS order_type, s.request->>'qty' AS qty, \
     s.request->>'notional' AS notional, s.request->>'limit_price' AS limit_price, \
     s.request->>'stop_price' AS stop_price, s.strategy_id, s.strategy_version, s.idea_id, \
     s.ts_submitted, (extract(epoch from s.updated_at) * 1e9)::bigint AS updated_ns, \
     (extract(epoch from now() - s.updated_at) * 1000)::bigint AS age_ms, \
     o.status AS oms_status, o.filled_qty AS oms_filled_qty, COUNT(*) OVER () AS total";

/// Pending first (failures can never starve them), and the OLDEST pending
/// first, so a burst of sends still in flight can never push a settled,
/// unconfirmed row off the page; failures newest first. The partial index
/// `order_submissions_unsettled_idx` (0024) serves it.
fn status_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM order_submissions s \
         LEFT JOIN oms_orders o ON o.order_id = s.client_order_id \
         WHERE (s.status = 'pending' AND 'pending' = ANY($1)) \
            OR (s.status = 'failed' AND 'failed' = ANY($1) \
                AND s.updated_at > now() - make_interval(secs => $2)) \
         ORDER BY (s.status = 'pending') DESC, \
                  CASE WHEN s.status = 'pending' THEN s.updated_at END ASC, \
                  s.updated_at DESC \
         LIMIT $3"
    )
}

fn ids_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM order_submissions s \
         LEFT JOIN oms_orders o ON o.order_id = s.client_order_id \
         WHERE s.client_order_id = ANY($1) \
         ORDER BY s.updated_at DESC \
         LIMIT $2"
    )
}

fn decode(r: &sqlx::postgres::PgRow) -> Result<(SubmissionListRow, i64), sqlx::Error> {
    Ok((
        SubmissionListRow {
            client_order_id: r.try_get("client_order_id")?,
            instrument_id: r.try_get("instrument_id")?,
            side: r.try_get("side")?,
            status: r.try_get("status")?,
            http_status: r.try_get("http_status")?,
            broker_order_id: r.try_get("broker_order_id")?,
            order_type: r.try_get("order_type")?,
            qty: r.try_get("qty")?,
            notional: r.try_get("notional")?,
            limit_price: r.try_get("limit_price")?,
            stop_price: r.try_get("stop_price")?,
            strategy_id: r.try_get("strategy_id")?,
            strategy_version: r.try_get("strategy_version")?,
            idea_id: r.try_get("idea_id")?,
            ts_submitted: r.try_get("ts_submitted")?,
            updated_ns: r.try_get("updated_ns")?,
            age_ms: r.try_get("age_ms")?,
            oms_status: r.try_get("oms_status")?,
            oms_filled_qty: r.try_get("oms_filled_qty")?,
        },
        r.try_get("total")?,
    ))
}

/// The rows and the filter's total. One statement per shape.
pub async fn fetch_submissions(
    pool: &PgPool,
    filter: &SubmissionFilter,
    limit: i64,
) -> Result<(Vec<SubmissionListRow>, i64), sqlx::Error> {
    let rows = match filter {
        SubmissionFilter::Statuses {
            statuses,
            since_secs,
        } => {
            let statuses: Vec<String> = statuses.iter().map(|s| s.to_string()).collect();
            sqlx::query(&status_sql())
                .bind(statuses)
                .bind(*since_secs as f64)
                .bind(limit)
                .fetch_all(pool)
                .await?
        }
        SubmissionFilter::Ids(ids) => {
            sqlx::query(&ids_sql())
                .bind(ids)
                .bind(limit.max(ids.len() as i64))
                .fetch_all(pool)
                .await?
        }
    };
    let mut total = 0;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let (row, t) = decode(r)?;
        total = t;
        out.push(row);
    }
    Ok((out, total))
}

pub fn missing_ids(requested: &[String], rows: &[SubmissionListRow]) -> Vec<String> {
    requested
        .iter()
        .filter(|id| !rows.iter().any(|r| &r.client_order_id == *id))
        .cloned()
        .collect()
}

async fn list_submissions(
    State(st): State<SubmissionsState>,
    Query(q): Query<SubmissionsQuery>,
) -> axum::response::Response {
    let filter = match parse_filter(&q) {
        Ok(f) => f,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response()
        }
    };
    let limit = clamp_limit(q.limit);
    match fetch_submissions(&st.pool, &filter, limit).await {
        Ok((rows, total)) => {
            let missing = match &filter {
                SubmissionFilter::Ids(ids) => Some(missing_ids(ids, &rows)),
                SubmissionFilter::Statuses { .. } => None,
            };
            Json(SubmissionList {
                total,
                settle_ms: st.settle.as_millis() as i64,
                submissions: rows
                    .into_iter()
                    .map(|r| row_to_view(r, st.settle))
                    .collect(),
                missing_ids: missing,
            })
            .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "list submissions failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "list_submissions" })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrokerLookupView {
    pub client_order_id: String,
    pub submission_status: String,
    pub at_broker: bool,
    pub broker_order_id: Option<String>,
    pub broker_status: Option<String>,
    /// The answer can be acted on: the broker holds the order, or the row is
    /// old enough that "no order" is not just "not arrived yet".
    pub conclusive: bool,
}

pub fn lookup_view(
    client_order_id: String,
    submission_status: String,
    found: Option<crate::submit::alpaca::BrokerOrderRef>,
    settled: bool,
) -> BrokerLookupView {
    let at_broker = found.is_some();
    BrokerLookupView {
        client_order_id,
        submission_status,
        at_broker,
        broker_order_id: found.as_ref().map(|f| f.id.clone()),
        broker_status: found.and_then(|f| f.status),
        conclusive: at_broker || settled,
    }
}

fn lookup_err(status: StatusCode, message: String) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// `GET /orders/submissions/{client_order_id}/broker`: asks the broker once
/// whether it holds an order under this id. Refuses, with no broker call, a
/// malformed id (400), an unknown one (404) and a row whose fate is already
/// recorded (409). Never writes the row.
pub async fn broker_lookup(
    State(st): State<SubmitState>,
    Extension(settle): Extension<SubmissionSettle>,
    Path(id): Path<String>,
) -> axum::response::Response {
    if let Err(msg) = client_id::validate(&id) {
        return lookup_err(StatusCode::BAD_REQUEST, msg.to_string());
    }
    let row = sqlx::query(
        "SELECT status, (extract(epoch from now() - updated_at) * 1000)::bigint AS age_ms \
         FROM order_submissions WHERE client_order_id = $1",
    )
    .bind(&id)
    .fetch_optional(&st.pool)
    .await;
    let (status, age_ms): (String, i64) = match row {
        Ok(Some(r)) => match (r.try_get("status"), r.try_get("age_ms")) {
            (Ok(s), Ok(a)) => (s, a),
            _ => {
                tracing::error!(client_order_id = %id, "submission row did not decode");
                return lookup_err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
            }
        },
        Ok(None) => {
            return lookup_err(
                StatusCode::NOT_FOUND,
                "no submission under this client_order_id".into(),
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "submission lookup read failed");
            return lookup_err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    };
    if !STATUSES.contains(&status.as_str()) {
        // The row's own status, from a closed set: never caller input.
        return lookup_err(
            StatusCode::CONFLICT,
            format!("nothing to ask: submission is {status}"),
        );
    }
    match st.client.order_by_client_order_id(&id).await {
        Ok(found) => {
            let settled = age_ms >= settle.0.as_millis() as i64;
            Json(lookup_view(id, status, found, settled)).into_response()
        }
        Err(e) => {
            tracing::warn!(client_order_id = %id, error = %e, "broker lookup failed");
            lookup_err(StatusCode::BAD_GATEWAY, "broker lookup failed".into())
        }
    }
}

/// The settle bound, as a router `Extension` (no `SubmitState` field).
#[derive(Debug, Clone, Copy)]
pub struct SubmissionSettle(pub Duration);

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "capy-6f1c2b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f";
    const ID2: &str = "capy-7f1c2b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f";

    fn q(status: Option<&str>, ids: Option<&str>) -> SubmissionsQuery {
        SubmissionsQuery {
            status: status.map(str::to_string),
            ids: ids.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn statuses_default_to_both_and_refuse_anything_else() {
        assert_eq!(
            parse_filter(&q(None, None)),
            Ok(SubmissionFilter::Statuses {
                statuses: vec!["pending", "failed"],
                since_secs: 86_400
            })
        );
        assert_eq!(
            parse_filter(&q(Some(" Pending ,pending"), None)),
            Ok(SubmissionFilter::Statuses {
                statuses: vec!["pending"],
                since_secs: 86_400
            })
        );
        // One fixed message whatever the input: nothing is echoed.
        let first = parse_filter(&q(Some("rejected"), None)).unwrap_err();
        for bad in ["submitted", "pending,nope", "<script>"] {
            assert_eq!(parse_filter(&q(Some(bad), None)).unwrap_err(), first);
        }
        assert!(!first.contains("<script>"));
    }

    #[test]
    fn since_and_limit_are_clamped() {
        let f = parse_filter(&SubmissionsQuery {
            since_secs: Some(1),
            ..Default::default()
        })
        .unwrap();
        assert!(matches!(
            f,
            SubmissionFilter::Statuses { since_secs: 60, .. }
        ));
        let f = parse_filter(&SubmissionsQuery {
            since_secs: Some(10_000_000),
            ..Default::default()
        })
        .unwrap();
        assert!(matches!(
            f,
            SubmissionFilter::Statuses {
                since_secs: 604_800,
                ..
            }
        ));
        assert_eq!(clamp_limit(None), 50);
        assert_eq!(clamp_limit(Some(0)), 1);
        assert_eq!(clamp_limit(Some(9_999)), 200);
    }

    #[test]
    fn ids_are_validated_deduped_capped_and_override_status() {
        assert_eq!(
            parse_filter(&q(Some("rejected"), Some(&format!("{ID}, {ID2},{ID}")))),
            Ok(SubmissionFilter::Ids(vec![ID.into(), ID2.into()]))
        );
        assert!(parse_filter(&q(None, Some("capy-nope"))).is_err());
        assert!(parse_filter(&q(None, Some(" , "))).is_err());
        let many: Vec<String> = (0..21)
            .map(|i| format!("capy-6f1c2b9e-1d2a-4c3b-9e8f-0a1b2c3d4e{i:02}"))
            .collect();
        assert_eq!(
            parse_filter(&q(None, Some(&many.join(",")))),
            Err("ids accepts at most 20 client_order_ids")
        );
    }

    fn row(status: &str, http: Option<i16>, age_ms: i64) -> SubmissionListRow {
        SubmissionListRow {
            client_order_id: ID.into(),
            instrument_id: "BTC-USD.X".into(),
            side: 1,
            status: status.into(),
            http_status: http,
            qty: Some("0.00010000".into()),
            limit_price: Some("64000.10".into()),
            age_ms,
            ..Default::default()
        }
    }

    #[test]
    fn rows_map_money_verbatim_with_origin_evidence_and_the_settle_boundary() {
        let settle = Duration::from_secs(240);
        let v = row_to_view(row("pending", None, 240_000), settle);
        assert_eq!(v.qty.as_deref(), Some("0.00010000"));
        assert_eq!(v.limit_price.as_deref(), Some("64000.10"));
        assert_eq!(v.origin, "MANUAL");
        assert_eq!(v.side, "BUY");
        assert!(v.settled, "at the bound is settled");
        assert!(!row_to_view(row("pending", None, 239_999), settle).settled);
        assert_eq!(v.evidence, None);
        assert_eq!(v.oms_status, None);

        let bot = row_to_view(
            SubmissionListRow {
                strategy_id: Some("mom-1".into()),
                strategy_version: Some(3),
                oms_status: Some(4),
                oms_filled_qty: Some(Decimal::new(1, 4)),
                ..row("pending", None, 1)
            },
            settle,
        );
        assert_eq!(bot.origin, "BOT");
        assert_eq!(bot.strategy_version, Some(3));
        assert_eq!(bot.oms_status.as_deref(), Some("FILLED"));
        assert_eq!(bot.oms_filled_qty.as_deref(), Some("0.0001"));
        // A version with no strategy is not attribution.
        let orphan = row_to_view(
            SubmissionListRow {
                strategy_id: Some(String::new()),
                strategy_version: Some(3),
                ..row("pending", None, 1)
            },
            settle,
        );
        assert_eq!((orphan.origin, orphan.strategy_version), ("MANUAL", None));

        assert_eq!(
            row_to_view(row("failed", Some(502), 1), settle).evidence,
            Some("broker_absent")
        );
        assert_eq!(
            row_to_view(row("failed", Some(0), 1), settle).evidence,
            Some("reconcile_absent")
        );
        assert_eq!(row_to_view(row("failed", None, 1), settle).evidence, None);
    }

    #[test]
    fn a_lookup_is_conclusive_when_held_or_settled() {
        let held = crate::submit::alpaca::BrokerOrderRef {
            id: "b-1".into(),
            status: Some("filled".into()),
        };
        let v = lookup_view(ID.into(), "pending".into(), Some(held), false);
        assert!(v.at_broker && v.conclusive);
        assert_eq!(v.broker_status.as_deref(), Some("filled"));
        let v = lookup_view(ID.into(), "pending".into(), None, false);
        assert!(!v.at_broker && !v.conclusive, "too young to say no");
        assert!(lookup_view(ID.into(), "pending".into(), None, true).conclusive);
    }

    #[test]
    fn the_settle_bound_defaults_from_the_http_timeout_and_refuses_garbage() {
        assert_eq!(default_settle_secs(15), 240);
        assert!(parse_settle("0").is_err());
        assert!(parse_settle("4m").is_err());
        assert!(parse_settle("-1").is_err());
        assert_eq!(parse_settle(" 300 ").unwrap(), Duration::from_secs(300));
    }

    #[test]
    fn missing_ids_are_the_requested_ones_without_a_row() {
        let rows = vec![row("submitted", Some(202), 1)];
        assert_eq!(
            missing_ids(&[ID.into(), ID2.into()], &rows),
            vec![ID2.to_string()]
        );
    }
}
