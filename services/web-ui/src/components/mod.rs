//! Small, reusable rsx components + pure styling helpers for web-ui.
//!
//! No headless component library is used here (spike finding, Task 1): SP1's
//! screens are a table + a form, built with plain rsx + Tailwind utility
//! classes. This module holds that plain-rsx styling glue.

use dioxus::prelude::*;
use dioxus_free_icons::icons::ld_icons::LdCircleCheck;
use dioxus_free_icons::Icon;

/// Row emphasis class for a leaderboard rank: top-3 get a highlight.
pub fn rank_row_class(rank: Option<u32>) -> &'static str {
    match rank {
        Some(1) => "bg-amber-100 font-semibold",
        Some(2) | Some(3) => "bg-amber-50",
        Some(_) => "",
        None => "text-slate-400 italic", // unranked (no backtest)
    }
}

/// Render proof for the Tailwind pipeline + `dioxus-free-icons`: a
/// Tailwind-styled button next to one icon, plus a sample leaderboard row
/// exercising `rank_row_class`. Mounted from `App` so both the server and
/// `wasm32-unknown-unknown` builds exercise the same integration. The real
/// leaderboard table (Task 4) will reuse `rank_row_class` per row instead of
/// this fixed demo call.
#[component]
pub fn StyledDemoButton() -> Element {
    rsx! {
        button {
            class: "inline-flex items-center gap-2 rounded-md bg-amber-100 px-4 py-2 font-semibold text-slate-700 hover:bg-amber-200",
            Icon { icon: LdCircleCheck, width: 18, height: 18 }
            "Ready"
        }
        div { class: "mt-2 rounded px-3 py-1 {rank_row_class(Some(1))}", "#1 demo-strategy" }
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
