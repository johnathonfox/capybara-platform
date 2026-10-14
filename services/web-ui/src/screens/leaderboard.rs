//! The confidence-leaderboard screen: the ranked-strategy table backed by
//! `api::leaderboard` (a proxy to core-api's `GET /leaderboard`). Every
//! metric is a decimal string on the wire and rendered verbatim here — never
//! parsed to `f64` (CLAUDE.md principle #4, money is never a float).
//!
//! `realized_pnl` is real FIFO-attributed realized P&L — computed by
//! core-api replaying every filled order through lot-attribution (see
//! `services/core-api/src/leaderboard.rs` module doc and
//! `docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md`)
//! — and is rendered as the "Realized P&L" column.
//!
//! Strategies with no backtest yet have `rank: None` and every metric
//! `None`; they are still shown (unranked), just visually muted via
//! `components::rank_row_class`.

use dioxus::prelude::*;

use crate::api::{leaderboard, LeaderboardEntry};
use crate::components::rank_row_class;

/// How a metric cell renders when the value is absent (no backtest).
pub fn metric_cell(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "—".to_string())
}

/// The rank cell: number, or "—" (unranked = no backtest).
pub fn rank_cell(rank: Option<u32>) -> String {
    rank.map(|r| r.to_string())
        .unwrap_or_else(|| "—".to_string())
}

/// The trade-count cell: number, or "—" (no backtest).
fn trades_cell(num_trades: Option<i64>) -> String {
    num_trades
        .map(|n| n.to_string())
        .unwrap_or_else(|| "—".to_string())
}

#[component]
pub fn Leaderboard() -> Element {
    // `use_resource`, not `use_server_future`: this screen is mounted behind
    // `RequireAuth` + `NavHeader`, and stacking a third suspense point on
    // top of theirs hits a Dioxus 0.7.9 fullstack hydration bug (see
    // `crate::auth::RequireAuth`'s doc comment) that leaves the page
    // permanently non-interactive after a fresh load. `use_resource` never
    // suspends, so the table always fills in after hydration instead of
    // reusing an SSR-computed value.
    let board = use_resource(leaderboard);

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Confidence leaderboard" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Strategies ranked by a composite of recomputed backtest metrics. Strategies with no backtest yet are listed unranked."
                }
                match board() {
                    None => rsx! {
                        div { class: "text-sm text-slate-500", "Loading leaderboard…" }
                    },
                    Some(Err(_)) => rsx! {
                        div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                            "Could not load the leaderboard. Please try again."
                        }
                    },
                    Some(Ok(entries)) => rsx! {
                        LeaderboardTable { entries }
                    },
                }
            }
        }
    }
}

#[component]
fn LeaderboardTable(entries: Vec<LeaderboardEntry>) -> Element {
    rsx! {
        div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-medium text-slate-500",
                    tr {
                        th { class: "px-4 py-2", scope: "col", "Rank" }
                        th { class: "px-4 py-2", scope: "col", "Strategy" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Score" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Sharpe" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Return %" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Max DD %" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Trades" }
                        th { class: "px-4 py-2 text-right", scope: "col", "Realized P&L" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for entry in entries.iter() {
                        {
                            let rank_text = rank_cell(entry.rank);
                            let score_text = metric_cell(&entry.score);
                            let sharpe_text = metric_cell(&entry.sharpe);
                            let return_text = metric_cell(&entry.total_return_pct);
                            let drawdown_text = metric_cell(&entry.max_drawdown_pct);
                            let trades_text = trades_cell(entry.num_trades);
                            rsx! {
                                tr { key: "{entry.id}", class: rank_row_class(entry.rank),
                                    td { class: "px-4 py-2 font-mono", "{rank_text}" }
                                    td { class: "px-4 py-2",
                                        // UI review: leaderboard ids now open the strategy.
                                        Link { to: crate::app::Route::StrategyDetail { id: entry.id.clone() }, class: "text-brand-strong hover:underline", "{entry.id}" }
                                    }
                                    td { class: "px-4 py-2 text-right font-mono", "{score_text}" }
                                    td { class: "px-4 py-2 text-right font-mono", "{sharpe_text}" }
                                    td { class: "px-4 py-2 text-right font-mono", "{return_text}" }
                                    td { class: "px-4 py-2 text-right font-mono", "{drawdown_text}" }
                                    td { class: "px-4 py-2 text-right font-mono", "{trades_text}" }
                                    td { class: "px-4 py-2 text-right font-mono font-semibold {crate::components::account_panel::tone_from_wire(&entry.realized_pnl)}", "{entry.realized_pnl}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_metrics_render_as_dash() {
        assert_eq!(metric_cell(&None), "—");
        assert_eq!(metric_cell(&Some("1.5".into())), "1.5");
        assert_eq!(rank_cell(None), "—");
        assert_eq!(rank_cell(Some(2)), "2");
    }
}
