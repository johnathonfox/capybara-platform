//! GET /leaderboard: rank strategies on a deterministic, auditable composite of
//! recomputed backtest metrics AND real realized P&L. No model-stated
//! numbers. Money is Decimal; every raw metric is returned so the rank can be
//! checked by hand.
//!
//! `realized_pnl` is real FIFO-attributed realized P&L, computed by replaying
//! every filled order through `fifo::realized_pnl_by_strategy`: broker-side
//! bracket/OCO close legs (which carry no `strategy_id` in `order_submissions`,
//! per cardinal rule #6) FIFO-match against the opening lot, so the P&L lands
//! on whichever strategy opened the position regardless of who — or what —
//! closed it. It DOES contribute to the score (see `W_PNL`).
pub mod fifo;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use contracts::proto::orders::{Side, Status};
use promotion::report::BacktestSummary;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};

// Weights sum to 1.0 (named, not magic). Sharpe-led. Tune here, in one place.
const W_SHARPE: f64 = 0.5;
const W_RETURN: f64 = 0.3;
const W_PNL: f64 = 0.2;

#[derive(Debug, Clone, PartialEq)]
pub struct StrategyMetrics {
    pub id: String,
    pub sharpe: Option<Decimal>,
    pub total_return_pct: Option<Decimal>,
    pub max_drawdown_pct: Option<Decimal>,
    pub num_trades: Option<i64>,
    // Real FIFO-attributed realized P&L (0 if no attributed fills). See
    // module doc.
    pub realized_pnl: Decimal,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub realized_pnl: String,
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
    let pnl: Vec<f64> = scored.iter().map(|m| to_f64(m.realized_pnl)).collect();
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
                    realized_pnl: m.realized_pnl.to_string(),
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
            realized_pnl: m.realized_pnl.to_string(),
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
/// `realized_pnl` (0 when it has no attributed fills) is computed by
/// replaying every filled order through `fifo::realized_pnl_by_strategy`
/// (see module doc for why P&L accrues to the lot's OPENER, not its closer).
/// Every filled order as an attribution-keyed [`fifo::Fill`].
///
/// Split out of [`fetch_metrics`] so the ATTRIBUTION KEY it builds is directly
/// observable. That is not a cosmetic refactor: `fetch_metrics` returns only
/// per-id sums, and per-id sums are version-invariant by construction, so
/// dropping `strategy_version` here changed no output anyone could assert on.
/// A mutation test confirmed it — silently building every key with
/// `version: None` left 354 unit tests and 3 leaderboard DB tests green. The
/// version matters from R-BL5's handover onward, where per-version buckets
/// decide real money attribution, so it needs a seam that can be tested before
/// then rather than after.
pub async fn fetch_fills(pool: &PgPool) -> Result<Vec<fifo::Fill>, sqlx::Error> {
    // Every order that moved shares, whatever its status (BACKLOG `F-23`): a
    // partial fill that was then cancelled or expired, or that still works,
    // moved them at the broker just as a `FILLED` order did, and the platform
    // trades the position it made (`submit::db::net_position` sums every
    // status). Left out, the open or close that later matches it was
    // FIFO-matched against some other lot on the instrument.
    //
    // Each is placed at its fill time, [`FILL_TS_NS`]: `oms_orders.ts_ns` is
    // the time of the order's LAST event, which for a cancelled one is the
    // cancel, not the fill.
    let fill_rows = sqlx::query(&format!(
        "SELECT {FILL_TS_NS} AS ts_ns, o.order_id AS order_id, \
                o.instrument_id AS instrument_id, \
                o.side AS side, o.filled_qty AS filled_qty, o.avg_fill_px AS avg_fill_px, \
                sub.strategy_id AS strategy_id, sub.strategy_version AS strategy_version \
         FROM oms_orders o \
         LEFT JOIN order_submissions sub ON o.order_id = sub.client_order_id \
         WHERE o.avg_fill_px IS NOT NULL AND o.filled_qty > 0 \
         ORDER BY 1, o.order_id"
    ))
    .bind(Status::Filled as i16)
    .fetch_all(pool)
    .await?;

    let mut fills: Vec<fifo::Fill> = fill_rows
        .iter()
        .filter_map(|r| {
            let side_i: i16 = r.get("side");
            let side = if side_i == Side::Sell as i16 {
                fifo::Side::Sell
            } else if side_i == Side::Buy as i16 {
                fifo::Side::Buy
            } else {
                return None; // ignore Unspecified sides
            };
            Some(fifo::Fill {
                ts_ns: r.get("ts_ns"),
                source: fifo::FillSource::Order(r.get("order_id")),
                instrument_id: r.get("instrument_id"),
                side,
                qty: r.get("filled_qty"),
                price: r.get("avg_fill_px"),
                // The key is (id, version). A NULL version is not version 1 --
                // it is the distinct "attributed to a strategy, version
                // unrecorded" bucket every pre-R-BL5 row lives in.
                strategy: r
                    .get::<Option<String>, _>("strategy_id")
                    .map(|id| fifo::StrategyKey {
                        id,
                        version: r.get::<Option<i32>, _>("strategy_version"),
                    }),
            })
        })
        .collect();

    // R-BL5 slice 4: merge handovers in as SYNTHETIC transfer pairs at the
    // mark. Each row becomes one fill consuming the old version's lots and one
    // opening equivalent lots for the new version, so `fifo`'s "P&L accrues to
    // whoever opened the lot" rule needs no exception and no second code path.
    //
    // These fills moved no money and touched no broker. `FillSource::Handover`
    // marks them so anything that counts trades can exclude them — nothing does
    // today (`num_trades` comes from the backtest report), and that is exactly
    // why the distinction has to exist before something starts to.
    let handover_rows = sqlx::query(
        "SELECT handover_id, instrument_id, from_id, from_version, to_id, to_version, \
                qty, mark_px, ts_ns \
         FROM strategy_handovers ORDER BY ts_ns, handover_id",
    )
    .fetch_all(pool)
    .await?;

    for r in &handover_rows {
        let qty: Decimal = r.get("qty");
        if qty.is_zero() {
            continue; // a transfer of nothing
        }
        let handover_id: i64 = r.get("handover_id");
        let mark_px: Decimal = r.get("mark_px");
        let ts_ns: i64 = r.get("ts_ns");
        let instrument_id: String = r.get("instrument_id");

        // A long position (qty > 0) is consumed by a Sell and reopened by a
        // Buy; a short inverts both. Getting this backwards is the sign error
        // `a_short_handover_attributes_with_the_correct_sign` pins.
        let (close_side, open_side) = if qty > Decimal::ZERO {
            (fifo::Side::Sell, fifo::Side::Buy)
        } else {
            (fifo::Side::Buy, fifo::Side::Sell)
        };

        // `*2` / `*2+1` keeps the close sorting before the open within one
        // handover, deterministically, without colliding with another row's
        // pair.
        fills.push(fifo::Fill {
            ts_ns,
            source: fifo::FillSource::Handover(handover_id * 2),
            instrument_id: instrument_id.clone(),
            side: close_side,
            qty: qty.abs(),
            price: mark_px,
            strategy: Some(fifo::StrategyKey {
                id: r.get("from_id"),
                version: r.get::<Option<i32>, _>("from_version"),
            }),
        });
        fills.push(fifo::Fill {
            ts_ns,
            source: fifo::FillSource::Handover(handover_id * 2 + 1),
            instrument_id,
            side: open_side,
            qty: qty.abs(),
            price: mark_px,
            strategy: Some(fifo::StrategyKey {
                id: r.get("to_id"),
                version: Some(r.get::<i32, _>("to_version")),
            }),
        });
    }

    // B5-BL9: Alpaca shaves its crypto taker fee IN KIND, so the ledger's
    // broker-reported fills overstate what we actually received.
    // `position_adjustments` carries the broker's OWN record of that shave, and
    // folding it in here is what stops crypto strategy P&L being overstated by
    // ~0.25% per side -- which feeds W_PNL on the leaderboard.
    //
    // Priced at ZERO, not at the CFEE's own `price`. Zero proceeds means
    // closing the dust realizes a loss equal to its cost basis -- which IS the
    // fee. Pricing it at the fill price would close the lot at breakeven and
    // make the cost vanish: it would look right and report nothing.
    //
    // Ordered by the fee's POSTING time, which the broker sets hours after the
    // fill it references (measured 2026-08-06: fill 01:05:53Z, fee 04:21:30Z).
    // That ordering is load bearing -- it guarantees the opening buy is already
    // a lot by the time this consumes it, so the correction can never open a
    // phantom short at price zero.
    //
    // The EXISTS guard mirrors `submit::db::net_position`, and for the same
    // reason: the ingest walks a lookback WINDOW, so a fee whose fills this
    // ledger never saw would otherwise be charged to whichever strategy
    // happened to trade that instrument next. Found live 2026-08-06. The fill
    // it asks for is placed at its FILL time, as above (`F-23`): a fee posted
    // between a partial fill and that order's cancel still finds it.
    let adjustment_rows = sqlx::query(&format!(
        "SELECT a.broker_activity_id, a.instrument_id, a.qty_delta, a.ts_ns, a.kind, \
                sub.strategy_id AS strategy_id, sub.strategy_version AS strategy_version \
         FROM position_adjustments a \
         LEFT JOIN LATERAL ( \
             SELECT s.strategy_id, s.strategy_version \
             FROM oms_orders o \
             JOIN order_submissions s ON o.order_id = s.client_order_id \
             WHERE o.instrument_id = a.instrument_id AND o.ts_ns <= a.ts_ns \
             ORDER BY o.ts_ns DESC \
             LIMIT 1 \
         ) sub ON TRUE \
         WHERE EXISTS (SELECT 1 FROM oms_orders o \
                       WHERE o.instrument_id = a.instrument_id \
                         AND o.filled_qty > 0 AND {FILL_TS_NS} <= a.ts_ns) \
         ORDER BY a.ts_ns, a.broker_activity_id"
    ))
    .bind(Status::Filled as i16)
    .fetch_all(pool)
    .await?;

    for r in &adjustment_rows {
        let qty_delta: Decimal = r.get("qty_delta");
        if qty_delta.is_zero() {
            continue;
        }
        let side = if qty_delta < Decimal::ZERO {
            fifo::Side::Sell
        } else {
            fifo::Side::Buy
        };
        // F-43: a split leg rescales the lots instead of selling them.
        let source = if r.get::<i16, _>("kind") == crate::submit::adjustments::KIND_SPLIT {
            fifo::FillSource::Split(r.get("broker_activity_id"))
        } else {
            fifo::FillSource::FeeInKind(r.get("broker_activity_id"))
        };
        fills.push(fifo::Fill {
            ts_ns: r.get("ts_ns"),
            source,
            instrument_id: r.get("instrument_id"),
            side,
            qty: qty_delta.abs(),
            price: Decimal::ZERO,
            // Only load bearing if this fill were to OPEN a lot, which the
            // ordering above prevents; realized P&L accrues to the lot's opener
            // regardless. Populated anyway so the fill is not anonymous if that
            // guarantee is ever broken.
            strategy: r
                .get::<Option<String>, _>("strategy_id")
                .map(|id| fifo::StrategyKey {
                    id,
                    version: r.get::<Option<i32>, _>("strategy_version"),
                }),
        });
    }

    Ok(fills)
}

/// How many version handovers moved a position into or out of `id` (gap #34).
///
/// Read off the synthetic pairs [`fetch_fills`] builds rather than queried
/// again, so it counts exactly the handovers the P&L figures include: a
/// zero-quantity row moved nothing and has no pair. Each handover encodes to
/// two sources, `h*2` and `h*2+1`, so a v1→v2 handover of one strategy, whose
/// two halves both carry `id`, counts once.
pub fn handovers_touching(fills: &[fifo::Fill], id: &str) -> usize {
    fills
        .iter()
        .filter(|f| f.strategy.as_ref().is_some_and(|k| k.id == id))
        .filter_map(|f| match f.source {
            fifo::FillSource::Handover(h) => Some(h.div_euclid(2)),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<i64>>()
        .len()
}

/// When an order's fills happened, as SQL over `oms_orders o` with `$1` bound
/// to `Status::Filled` (BACKLOG `F-23`).
///
/// A `FILLED` order keeps `o.ts_ns`: its last advancing event is the fill
/// that completed it, and those figures stand as they were. Any other order
/// takes its newest `fill` or `partial_fill` event from `oms_order_events`,
/// because its `ts_ns` is overwritten by every later event (`oms::state`): a
/// cancelled order carries the cancel time. An order with no fill event
/// (reconcile saw only the terminal `canceled` frame carrying a fill) falls
/// back to `o.ts_ns`, the best time this ledger has.
const FILL_TS_NS: &str = "CASE WHEN o.status = $1 THEN o.ts_ns \
     ELSE COALESCE((SELECT max(e.ts_ns) FROM oms_order_events e \
                    WHERE e.order_id = o.order_id \
                      AND e.event IN ('fill', 'partial_fill')), o.ts_ns) END";

/// Orders on this account that moved shares no realized figure can count:
/// a fill with no fill price, or no recognisable side (BACKLOG `F-23`).
///
/// Before `F-23` this counted every partial fill that was not `FILLED`,
/// because [`fetch_fills`] read `FILLED` orders only. It now reads every order
/// with a fill, so what remains is the order whose fill it cannot price or
/// place in the book. The damage is the same if it happens: the platform still
/// trades the position (`net_position` sums every status), so a later open or
/// close is FIFO-matched against some other lot on that instrument. Account-
/// wide on purpose: such an order can be any strategy's.
pub async fn filled_orders_not_counted(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM oms_orders \
         WHERE filled_qty > 0 AND (avg_fill_px IS NULL OR side NOT IN ($1, $2))",
    )
    .bind(Side::Buy as i16)
    .bind(Side::Sell as i16)
    .fetch_one(pool)
    .await
}

pub async fn fetch_metrics(pool: &PgPool) -> Result<Vec<StrategyMetrics>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT s.id AS id, latest.report AS report \
         FROM (SELECT DISTINCT id FROM strategies) s \
         LEFT JOIN ( \
             SELECT DISTINCT ON (id) id, report \
             FROM strategy_promotions \
             ORDER BY id, version DESC, promotion_id DESC \
         ) latest ON latest.id = s.id \
         ORDER BY s.id",
    )
    .fetch_all(pool)
    .await?;

    let fills = fetch_fills(pool).await?;

    // One row per STRATEGY, summed across versions -- the leaderboard lists
    // strategies, not versions. `fifo`'s finer per-version key exists for
    // R-BL5's handover; exposing it is deliberately out of scope here, and
    // `per_id_totals_are_invariant_under_erasing_versions` pins that this sum
    // cannot move for existing data because versioning was introduced.
    let realized = fifo::realized_pnl_by_id(&fills);

    Ok(rows
        .into_iter()
        .map(|r| {
            let id = r.get::<String, _>("id");
            let report = r.get::<Option<serde_json::Value>, _>("report");
            let realized_pnl = realized.get(&id).copied().unwrap_or(Decimal::ZERO);
            let backtest = parse_backtest(report);
            StrategyMetrics {
                id,
                sharpe: backtest.as_ref().map(|b| b.sharpe),
                total_return_pct: backtest.as_ref().map(|b| b.total_return_pct),
                max_drawdown_pct: backtest.as_ref().map(|b| b.max_drawdown_pct),
                num_trades: backtest.as_ref().map(|b| b.num_trades as i64),
                realized_pnl,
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

    /// "a" dominates "b" on sharpe AND return by enough margin that it still
    /// ranks #1 even though "b" has the far larger `realized_pnl` — with
    /// W_SHARPE = 0.5 / W_RETURN = 0.3 / W_PNL = 0.2, normalize() maps the
    /// higher of each metric to 1.0 and the lower to 0.0 (only two scored
    /// entries here), so score_a = 0.5*1 + 0.3*1 + 0.2*0 = 0.8 and
    /// score_b = 0.5*0 + 0.3*0 + 0.2*1 = 0.2 — sharpe+return still dominate
    /// pnl's 0.2 weight. (See `realized_pnl_affects_ranking_when_sharpe_and_
    /// return_tie` below for a case where pnl actually decides the ranking.)
    #[test]
    fn ranks_by_composite_desc_and_appends_unranked() {
        let m = vec![
            StrategyMetrics {
                id: "a".into(),
                sharpe: Some(dec("2.0")),
                total_return_pct: Some(dec("10")),
                max_drawdown_pct: Some(dec("5")),
                num_trades: Some(30),
                realized_pnl: dec("-1000"),
            },
            StrategyMetrics {
                id: "b".into(),
                sharpe: Some(dec("1.0")),
                total_return_pct: Some(dec("2")),
                max_drawdown_pct: Some(dec("8")),
                num_trades: Some(10),
                realized_pnl: dec("5000"),
            },
            StrategyMetrics {
                id: "z".into(),
                sharpe: None,
                total_return_pct: None,
                max_drawdown_pct: None,
                num_trades: None,
                realized_pnl: dec("0"),
            },
        ];
        let out = score_cohort(m);
        assert_eq!(out[0].id, "a");
        assert_eq!(out[0].rank, Some(1));
        assert_eq!(out[0].score.as_deref(), Some("0.8000"));
        assert_eq!(out[1].id, "b");
        assert_eq!(out[1].rank, Some(2));
        assert_eq!(out[1].score.as_deref(), Some("0.2000"));
        assert_eq!(out[2].id, "z");
        assert_eq!(out[2].rank, None);
        assert!(out[0].score.is_some() && out[2].score.is_none());
    }

    /// Proves `realized_pnl` DOES affect ranking under the restored
    /// W_PNL = 0.2: "a" and "b" are IDENTICAL on sharpe and total_return_pct
    /// (the only other scored inputs), so realized_pnl is the sole
    /// tiebreaker — the strategy with the higher realized_pnl must rank #1.
    #[test]
    fn realized_pnl_affects_ranking_when_sharpe_and_return_tie() {
        let m = vec![
            StrategyMetrics {
                id: "a".into(),
                sharpe: Some(dec("1.5")),
                total_return_pct: Some(dec("10")),
                max_drawdown_pct: Some(dec("5")),
                num_trades: Some(20),
                realized_pnl: dec("100"),
            },
            StrategyMetrics {
                id: "b".into(),
                sharpe: Some(dec("1.5")),
                total_return_pct: Some(dec("10")),
                max_drawdown_pct: Some(dec("5")),
                num_trades: Some(20),
                realized_pnl: dec("-100"),
            },
        ];
        let out = score_cohort(m);
        assert_eq!(out[0].id, "a");
        assert_eq!(out[0].rank, Some(1));
        assert_eq!(out[1].id, "b");
        assert_eq!(out[1].rank, Some(2));
        let score_a: f64 = out[0].score.as_ref().unwrap().parse().unwrap();
        let score_b: f64 = out[1].score.as_ref().unwrap().parse().unwrap();
        assert!(score_a > score_b);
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
                realized_pnl: dec("1"),
            },
            StrategyMetrics {
                id: "b".into(),
                sharpe: Some(dec("1")),
                total_return_pct: Some(dec("1")),
                max_drawdown_pct: Some(dec("1")),
                num_trades: Some(1),
                realized_pnl: dec("1"),
            },
        ];
        let out = score_cohort(m);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|e| e.score.is_some()));
    }

    fn handover_half(h: i64, id: &str, version: i32) -> fifo::Fill {
        fifo::Fill {
            ts_ns: 1,
            source: fifo::FillSource::Handover(h),
            instrument_id: "X".into(),
            side: fifo::Side::Sell,
            qty: dec("1"),
            price: dec("10"),
            strategy: Some(fifo::StrategyKey {
                id: id.into(),
                version: Some(version),
            }),
        }
    }

    #[test]
    fn a_handover_counts_once_for_each_strategy_it_touches() {
        let fills = vec![
            // Handover 7: s v1 -> s v2. Both halves carry `s`.
            handover_half(14, "s", 1),
            handover_half(15, "s", 2),
            // Handover 8: t v3 -> s v4, which touches both.
            handover_half(16, "t", 3),
            handover_half(17, "s", 4),
            fifo::Fill {
                source: fifo::FillSource::Order("o1".into()),
                ..handover_half(0, "s", 1)
            },
        ];
        assert_eq!(handovers_touching(&fills, "s"), 2);
        assert_eq!(handovers_touching(&fills, "t"), 1);
        assert_eq!(handovers_touching(&fills, "u"), 0);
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
