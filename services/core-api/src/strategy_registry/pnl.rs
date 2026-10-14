//! `GET /strategies/{id}/pnl`: one strategy's realized P&L per version
//! (gap #34).
//!
//! The leaderboard's own FIFO attribution ([`crate::leaderboard::fetch_fills`]
//! and [`fifo::realized_pnl_by_strategy`]) split by version, so the rows add up
//! to the leaderboard's figure and there is no second P&L computation to keep
//! in step. The figures are ATTRIBUTED, not cash:
//! - a closed lot is credited to the version that opened it;
//! - a handover re-bases open lots at a mark that moved no money.
//!
//! The view says so (`attributed: true`) so the page cannot present them as
//! the broker's realized P&L.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Serialize;
use serde_json::json;

use crate::leaderboard::{self, fifo};
use crate::strategy_registry::StrategyRegistryState;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionPnl {
    /// `null` is the unrecorded bucket: orders sent without a version (a bot
    /// run from a spec file, or orders from before versions were recorded).
    /// Never version 1.
    pub version: Option<i32>,
    pub realized_pnl: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StrategyPnlView {
    pub id: String,
    /// Always true: these are attribution figures, not the broker's cash.
    pub attributed: bool,
    /// Exactly the leaderboard's `realized_pnl` for this id.
    pub realized_pnl_total: String,
    /// Newest version first, the unrecorded bucket last. A version with no
    /// closed lot has no row.
    pub by_version: Vec<VersionPnl>,
    /// Version handovers that re-based this strategy's positions at a mark.
    pub handovers: usize,
    /// Account-wide orders that moved shares no realized figure can count: a
    /// fill with no fill price or no side (`leaderboard::filled_orders_not_counted`,
    /// BACKLOG F-23).
    pub filled_orders_not_counted: i64,
}

/// Pure: the view for `id` over every fill the leaderboard reads.
pub fn build(id: &str, fills: &[fifo::Fill], filled_orders_not_counted: i64) -> StrategyPnlView {
    // The total is the leaderboard's own computation, not a re-sum of the rows,
    // so the two can be compared character for character.
    let total = fifo::realized_pnl_by_id(fills)
        .get(id)
        .copied()
        .unwrap_or_default();
    StrategyPnlView {
        id: id.to_string(),
        attributed: true,
        realized_pnl_total: total.to_string(),
        by_version: fifo::realized_pnl_versions_of(fills, id)
            .into_iter()
            .map(|(version, pnl)| VersionPnl {
                version,
                realized_pnl: pnl.to_string(),
            })
            .collect(),
        handovers: leaderboard::handovers_touching(fills, id),
        filled_orders_not_counted,
    }
}

/// `GET /strategies/{id}/pnl`. An id with no fills answers 200 with no rows,
/// as `/promotions` does. A database error is a 500, never an empty view:
/// "no closed trades" is a claim this route must not make when it could not
/// look.
pub(crate) async fn strategy_pnl(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let fills = match leaderboard::fetch_fills(&st.pool).await {
        Ok(f) => f,
        Err(e) => return internal("fetch_fills", &e),
    };
    let not_counted = match leaderboard::filled_orders_not_counted(&st.pool).await {
        Ok(n) => n,
        Err(e) => return internal("filled_orders_not_counted", &e),
    };
    Json(build(&id, &fills, not_counted)).into_response()
}

fn internal(what: &str, e: &sqlx::Error) -> axum::response::Response {
    tracing::error!(error = %e, what, "strategy pnl query failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": "internal" })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn fill(
        ts: i64,
        side: fifo::Side,
        px: &str,
        source: fifo::FillSource,
        key: Option<(&str, Option<i32>)>,
    ) -> fifo::Fill {
        fifo::Fill {
            ts_ns: ts,
            source,
            instrument_id: "X".into(),
            side,
            qty: Decimal::ONE,
            price: px.parse().unwrap(),
            strategy: key.map(|(id, version)| fifo::StrategyKey {
                id: id.into(),
                version,
            }),
        }
    }

    /// v1 opens at 100, a handover re-bases it to v2 at 110, an untagged close
    /// at 120: v1 is credited +10, v2 +10, and the total is the leaderboard's
    /// +20.
    #[test]
    fn a_handover_splits_one_round_trip_across_two_versions() {
        use fifo::{FillSource::*, Side::*};
        let fills = vec![
            fill(1, Buy, "100", Order("o1".into()), Some(("s", Some(1)))),
            fill(2, Sell, "110", Handover(10), Some(("s", Some(1)))),
            fill(2, Buy, "110", Handover(11), Some(("s", Some(2)))),
            fill(3, Sell, "120", Order("o2".into()), None),
        ];
        let v = build("s", &fills, 3);
        assert_eq!(
            v,
            StrategyPnlView {
                id: "s".into(),
                attributed: true,
                realized_pnl_total: "20".into(),
                by_version: vec![
                    VersionPnl {
                        version: Some(2),
                        realized_pnl: "10".into()
                    },
                    VersionPnl {
                        version: Some(1),
                        realized_pnl: "10".into()
                    },
                ],
                handovers: 1,
                filled_orders_not_counted: 3,
            }
        );
    }

    #[test]
    fn the_unrecorded_bucket_serializes_as_null_and_amounts_as_strings() {
        use fifo::{FillSource::*, Side::*};
        let fills = vec![
            fill(1, Buy, "50", Order("o1".into()), Some(("s", None))),
            fill(2, Sell, "45", Order("o2".into()), None),
        ];
        let j = serde_json::to_value(build("s", &fills, 0)).unwrap();
        assert_eq!(
            j["by_version"],
            json!([{ "version": null, "realized_pnl": "-5" }])
        );
        assert_eq!(j["realized_pnl_total"], json!("-5"));
        assert_eq!(j["attributed"], json!(true));
    }

    #[test]
    fn an_id_with_no_fills_has_no_rows_and_a_zero_total() {
        let v = build("nobody", &[], 0);
        assert!(v.by_version.is_empty());
        assert_eq!(v.realized_pnl_total, "0");
        assert_eq!(v.handovers, 0);
    }
}
