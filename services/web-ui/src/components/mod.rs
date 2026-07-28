//! Small, reusable rsx components + pure styling helpers for web-ui.
//!
//! No headless component library is used here (spike finding, Task 1): SP1's
//! screens are a table + a form, built with plain rsx + Tailwind utility
//! classes. This module holds that plain-rsx styling glue. Icons come from
//! `dioxus-free-icons` and are used directly in the screens (e.g. the login
//! header).

use dioxus::prelude::*;

use crate::app::Route;

pub mod capabilities;
pub mod chart;

/// Shared top nav for authed screens (Dashboard, Leaderboard): a link to
/// each so a user landing on either can reach the other in one click, plus
/// the deployment badge (paper/live, and a banner when trading is disarmed).
#[component]
pub fn NavHeader() -> Element {
    rsx! {
        nav { class: "flex items-center gap-4 border-b border-slate-200 bg-white px-6 py-3 text-sm font-medium text-slate-600",
            Link { to: Route::Dashboard {}, class: "hover:text-slate-900", "Dashboard" }
            Link { to: Route::Leaderboard {}, class: "hover:text-slate-900", "Leaderboard" }
            span { class: "ml-auto", capabilities::ModeBadge {} }
        }
    }
}

/// Row emphasis class for a leaderboard rank: top-3 get a highlight.
pub fn rank_row_class(rank: Option<u32>) -> &'static str {
    match rank {
        Some(1) => "bg-amber-100 font-semibold",
        Some(2) | Some(3) => "bg-amber-50",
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
