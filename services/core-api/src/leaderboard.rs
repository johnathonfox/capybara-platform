//! GET /leaderboard: rank strategies on a deterministic, auditable composite of
//! recomputed backtest metrics only. No model-stated numbers. Money is
//! Decimal; every raw metric is returned so the rank can be checked by hand.
//!
//! `entry_cash_flow` is returned as a display/audit column but does NOT
//! contribute to the score (see `W_PNL`). It sums only the ENTRY leg of a
//! trade: explicit closes carry `strategy_id: None`, and bracket/OCO child
//! legs — the dominant way bot positions close, per cardinal rule #6 — are
//! broker-generated and never inserted into `order_submissions`. So this is
//! realized cash flow of ATTRIBUTED (entry-only) legs, NOT full realized P&L:
//! a long strategy always shows a negative value and a short always positive,
//! regardless of whether the trades won. Full P&L needs close-leg +
//! bracket-child attribution via position lineage — a separate future slice.

// `pub`, not private: nothing calls `realized_pnl_by_strategy` yet — Task 2
// wires it into this module's query. Matching the lib-crate convention (pub
// items in a lib crate are presumed part of the API surface and so skip the
// dead_code lint) rather than `#[allow(dead_code)]` (no precedent for that
// attribute in this repo).
pub mod fifo;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use contracts::proto::orders::{Side, Status};
use promotion::report::BacktestSummary;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};

// Weights sum to 1.0 (named, not magic). Sharpe-led. Tune here, in one place.
const W_SHARPE: f64 = 0.625;
const W_RETURN: f64 = 0.375;
// 0 UNTIL close-leg/bracket-child attribution lands (see module doc):
// `entry_cash_flow` only captures entry legs today, so a P&L term computed
// from it would rank on entries-only data rather than real P&L. Ranking
// excludes it entirely; the field is still computed and returned below as a
// display/audit column.
const W_PNL: f64 = 0.0;

#[derive(Debug, Clone, PartialEq)]
pub struct StrategyMetrics {
    pub id: String,
    pub sharpe: Option<Decimal>,
    pub total_return_pct: Option<Decimal>,
    pub max_drawdown_pct: Option<Decimal>,
    pub num_trades: Option<i64>,
    // Realized cash flow of ATTRIBUTED (entry-only) legs — NOT full P&L;
    // close/bracket-child legs are not yet attributed (0 if no attributed
    // fills). See module doc.
    pub entry_cash_flow: Decimal,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub entry_cash_flow: String,
    pub score: Option<String>,
}

fn to_f64(d: Decimal) -> f64 {
    use rust_decimal::prelude::ToPrimitive;
    d.to_f64().unwrap_or(0.0)
}

/// Min-max normalize to [0,1]; a degenerate (all-equal) cohort maps to 0.5.
fn normalize(values: &[f64]) -> Vec<f64> {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for &v in values {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let span = hi - lo;
    values
        .iter()
        .map(|&v| {
            if span.abs() < f64::EPSILON {
                0.5
            } else {
                (v - lo) / span
            }
        })
        .collect()
}

/// Rank the cohort: backtested strategies scored + ranked (desc, id tiebreak);
/// non-backtested appended unranked. Pure + deterministic.
pub fn score_cohort(metrics: Vec<StrategyMetrics>) -> Vec<LeaderboardEntry> {
    let (scored, unscored): (Vec<_>, Vec<_>) =
        metrics.into_iter().partition(|m| m.sharpe.is_some());

    let sharpe: Vec<f64> = scored.iter().map(|m| to_f64(m.sharpe.unwrap())).collect();
    let ret: Vec<f64> = scored
        .iter()
        .map(|m| m.total_return_pct.map(to_f64).unwrap_or(0.0))
        .collect();
    // Normalized but multiplied by W_PNL = 0.0 below (see module doc /
    // W_PNL comment) — kept for shape symmetry with sharpe/return; harmless.
    let pnl: Vec<f64> = scored.iter().map(|m| to_f64(m.entry_cash_flow)).collect();
    let (ns, nr, np) = (normalize(&sharpe), normalize(&ret), normalize(&pnl));

    let mut scored_entries: Vec<(f64, LeaderboardEntry)> = scored
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let score = W_SHARPE * ns[i] + W_RETURN * nr[i] + W_PNL * np[i];
            (
                score,
                LeaderboardEntry {
                    rank: None,
                    id: m.id,
                    sharpe: m.sharpe.map(|d| d.to_string()),
                    total_return_pct: m.total_return_pct.map(|d| d.to_string()),
                    max_drawdown_pct: m.max_drawdown_pct.map(|d| d.to_string()),
                    num_trades: m.num_trades,
                    entry_cash_flow: m.entry_cash_flow.to_string(),
                    score: Some(format!("{score:.4}")),
                },
            )
        })
        .collect();
    scored_entries.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.id.cmp(&b.1.id))
    });

    let mut out: Vec<LeaderboardEntry> = scored_entries
        .into_iter()
        .enumerate()
        .map(|(i, (_, mut e))| {
            e.rank = Some(i as u32 + 1);
            e
        })
        .collect();
    let mut rest: Vec<LeaderboardEntry> = unscored
        .into_iter()
        .map(|m| LeaderboardEntry {
            rank: None,
            id: m.id,
            sharpe: None,
            total_return_pct: None,
            max_drawdown_pct: None,
            num_trades: None,
            entry_cash_flow: m.entry_cash_flow.to_string(),
            score: None,
        })
        .collect();
    rest.sort_by(|a, b| a.id.cmp(&b.id));
    out.append(&mut rest);
    out
}

/// Parse `report->'backtest'` (jsonb) into `promotion::BacktestSummary`,
/// tolerating a missing/unparseable report — per the legacy lesson "never
/// trust model-stated numbers," only `backtest.*` fields are ever read here
/// (never a `confidence`/model-stated field), and any parse failure just
/// leaves the strategy unranked instead of erroring the whole endpoint.
fn parse_backtest(report: Option<serde_json::Value>) -> Option<BacktestSummary> {
    let report = report?;
    let backtest = report.get("backtest")?.clone();
    serde_json::from_value::<BacktestSummary>(backtest).ok()
}

/// Pool-only query shell (mirrors `submit::orders::fetch_orders`'s DB-IT
/// convention): every registry strategy `id` is listed; its latest
/// promotion's `backtest` metrics are attached when parseable, and its
/// entry-leg cash flow (0 when it has no attributed fills) from `oms_orders`
/// joined through `order_submissions.strategy_id`. This aggregate only ever
/// sees ENTRY legs (see module doc) — close/bracket-child legs are not yet
/// attributed, so it is not full realized P&L.
pub async fn fetch_metrics(pool: &PgPool) -> Result<Vec<StrategyMetrics>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT s.id AS id, latest.report AS report, cash.entry_cash_flow AS entry_cash_flow \
         FROM (SELECT DISTINCT id FROM strategies) s \
         LEFT JOIN ( \
             SELECT DISTINCT ON (id) id, report \
             FROM strategy_promotions \
             ORDER BY id, version DESC, promotion_id DESC \
         ) latest ON latest.id = s.id \
         LEFT JOIN ( \
             SELECT sub.strategy_id, \
                    SUM((CASE WHEN o.side = $1 THEN 1 ELSE -1 END) * o.filled_qty * o.avg_fill_px) AS entry_cash_flow \
             FROM oms_orders o \
             JOIN order_submissions sub ON o.order_id = sub.client_order_id \
             WHERE sub.strategy_id IS NOT NULL \
               AND o.status = $2 \
               AND o.avg_fill_px IS NOT NULL \
             GROUP BY sub.strategy_id \
         ) cash ON cash.strategy_id = s.id \
         ORDER BY s.id",
    )
    .bind(Side::Sell as i16)
    .bind(Status::Filled as i16)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let id = r.get::<String, _>("id");
            let report = r.get::<Option<serde_json::Value>, _>("report");
            let entry_cash_flow = r
                .get::<Option<Decimal>, _>("entry_cash_flow")
                .unwrap_or(Decimal::ZERO);
            let backtest = parse_backtest(report);
            StrategyMetrics {
                id,
                sharpe: backtest.as_ref().map(|b| b.sharpe),
                total_return_pct: backtest.as_ref().map(|b| b.total_return_pct),
                max_drawdown_pct: backtest.as_ref().map(|b| b.max_drawdown_pct),
                num_trades: backtest.as_ref().map(|b| b.num_trades as i64),
                entry_cash_flow,
            }
        })
        .collect())
}

pub async fn leaderboard(State(pool): State<PgPool>) -> axum::response::Response {
    match fetch_metrics(&pool).await {
        Ok(metrics) => (StatusCode::OK, Json(score_cohort(metrics))).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": format!("leaderboard: {e}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// "a" dominates "b" on both scored metrics (sharpe AND return), so it
    /// ranks #1 regardless of weights. `entry_cash_flow` is set up the
    /// opposite way on purpose — "a" has a terrible value and "b" a huge one
    /// — to prove W_PNL = 0.0 means it has zero say in the ranking: under the
    /// old (buggy) weights this cash-flow gap would have clawed back some of
    /// "b"'s deficit; under the new weights it changes nothing. Recomputed
    /// under W_SHARPE = 0.625 / W_RETURN = 0.375 / W_PNL = 0.0 with only two
    /// scored entries, normalize() maps the higher of each metric to 1.0 and
    /// the lower to 0.0, so score_a = 0.625*1 + 0.375*1 = 1.0 and
    /// score_b = 0.625*0 + 0.375*0 = 0.0 — same ordering as before the fix.
    #[test]
    fn ranks_by_composite_desc_and_appends_unranked() {
        let m = vec![
            StrategyMetrics {
                id: "a".into(),
                sharpe: Some(dec("2.0")),
                total_return_pct: Some(dec("10")),
                max_drawdown_pct: Some(dec("5")),
                num_trades: Some(30),
                entry_cash_flow: dec("-1000"),
            },
            StrategyMetrics {
                id: "b".into(),
                sharpe: Some(dec("1.0")),
                total_return_pct: Some(dec("2")),
                max_drawdown_pct: Some(dec("8")),
                num_trades: Some(10),
                entry_cash_flow: dec("5000"),
            },
            StrategyMetrics {
                id: "z".into(),
                sharpe: None,
                total_return_pct: None,
                max_drawdown_pct: None,
                num_trades: None,
                entry_cash_flow: dec("0"),
            },
        ];
        let out = score_cohort(m);
        assert_eq!(out[0].id, "a");
        assert_eq!(out[0].rank, Some(1));
        assert_eq!(out[0].score.as_deref(), Some("1.0000"));
        assert_eq!(out[1].id, "b");
        assert_eq!(out[1].rank, Some(2));
        assert_eq!(out[1].score.as_deref(), Some("0.0000"));
        assert_eq!(out[2].id, "z");
        assert_eq!(out[2].rank, None);
        assert!(out[0].score.is_some() && out[2].score.is_none());
    }

    #[test]
    fn degenerate_cohort_does_not_divide_by_zero() {
        let m = vec![
            StrategyMetrics {
                id: "a".into(),
                sharpe: Some(dec("1")),
                total_return_pct: Some(dec("1")),
                max_drawdown_pct: Some(dec("1")),
                num_trades: Some(1),
                entry_cash_flow: dec("1"),
            },
            StrategyMetrics {
                id: "b".into(),
                sharpe: Some(dec("1")),
                total_return_pct: Some(dec("1")),
                max_drawdown_pct: Some(dec("1")),
                num_trades: Some(1),
                entry_cash_flow: dec("1"),
            },
        ];
        let out = score_cohort(m);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|e| e.score.is_some()));
    }

    #[test]
    fn parse_backtest_none_on_missing_or_malformed_report() {
        assert_eq!(parse_backtest(None), None);
        assert_eq!(parse_backtest(Some(serde_json::json!({}))), None);
        assert_eq!(
            parse_backtest(Some(
                serde_json::json!({"backtest": {"sharpe": "not-a-number"}})
            )),
            None
        );
    }

    #[test]
    fn parse_backtest_parses_a_well_formed_report() {
        let report = serde_json::json!({
            "spec_id": "s1",
            "version": 1,
            "backtest": {"sharpe": "1.5", "max_drawdown_pct": "10", "total_return_pct": "25", "num_trades": 42},
        });
        let bt = parse_backtest(Some(report)).unwrap();
        assert_eq!(bt.sharpe, dec("1.5"));
        assert_eq!(bt.total_return_pct, dec("25"));
        assert_eq!(bt.max_drawdown_pct, dec("10"));
        assert_eq!(bt.num_trades, 42);
    }
}
