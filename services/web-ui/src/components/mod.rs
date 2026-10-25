//! Small, reusable rsx components + pure styling helpers for web-ui.
//!
//! No headless component library is used here (spike finding, Task 1): SP1's
//! screens are a table + a form, built with plain rsx + Tailwind utility
//! classes. This module holds that plain-rsx styling glue. Icons come from
//! `dioxus-free-icons` and are used directly in the screens (e.g. the login
//! header).

pub mod account_panel;
/// New strategy: briefs for the agents to author (DECISIONS 22).
pub mod brief_panel;
pub mod capabilities;
pub mod chart;
pub mod feed_status;
pub mod feeds;
pub mod idea_runs;
pub mod idea_status;
pub mod market_session;
pub mod order_ticket;
pub mod positions_panel;
/// The daily idea scan's pause switch on the Ideas screen (DECISIONS 26).
pub mod scan_pause;
/// The app shell every protected route renders inside: mode strip, side
/// nav, top bar and account bar (UI review, 2026-10).
pub mod shell;
/// The banner for strategies the registry says are active but which nothing
/// confirms are running (R-BL6). Rendered from the drift fetch, not from a
/// strategy row: a never-deployed strategy has no row to hang a warning on.
pub mod strategy_drift;
pub mod strategy_fleet;
pub mod system_health;
pub mod system_panel;
/// Design-system building blocks: button classes, chips, the refresh tick.
pub mod ui;
/// The banner for close orders whose fate was never established (B4-BL4).
/// Deliberately outside `positions_panel`: it renders from the key store, not
/// from the table rows, so it survives the row disappearing.
pub mod unconfirmed_submissions;
pub mod unresolved_keys;

/// Row emphasis class for a leaderboard rank: top-3 get a highlight.
pub fn rank_row_class(rank: Option<u32>) -> &'static str {
    match rank {
        Some(1) => "bg-brand-dim font-semibold",
        Some(2) | Some(3) => "bg-slate-100",
        Some(_) => "",
        None => "text-slate-400 italic", // unranked (no backtest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_ranks_and_unranked_get_distinct_classes() {
        assert!(rank_row_class(Some(1)).contains("font-semibold"));
        assert_ne!(rank_row_class(Some(2)), rank_row_class(Some(1)));
        assert!(rank_row_class(None).contains("italic"));
        assert_eq!(rank_row_class(Some(9)), "");
    }
}
