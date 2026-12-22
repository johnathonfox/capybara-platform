use dioxus::prelude::*;

use crate::auth::RequireAuth;
use crate::screens::admin_panic::AdminPanic;
use crate::screens::dashboard::Dashboard;
use crate::screens::factory::StrategyFactory;
use crate::screens::idea_detail::IdeaDetail;
use crate::screens::ideas::Ideas;
use crate::screens::leaderboard::Leaderboard;
use crate::screens::login::Login;
use crate::screens::net_worth::NetWorth;
use crate::screens::scanner::Scanner;
use crate::screens::setup::Setup;
use crate::screens::strategy_detail::StrategyDetail;
use crate::screens::system_health::SystemHealth;
use crate::screens::trading::{Trading, TradingIdea, TradingScan};
use crate::screens::watch::Watch;
use crate::screens::watch_symbol::WatchSymbol;

pub use route::Route;

/// `Route` lives in its own module so one lint allowance can cover the code
/// dioxus's `Routable` derive generates beside it. From Rust 1.100 that
/// generated code trips `unreachable_code` (an "unreachable call" at the
/// derive), which `-D warnings` turns into a build error; none of our own code
/// is involved, and the allowance reaches nothing else in this file.
mod route {
    #![allow(unreachable_code)]

    use super::*;

    #[derive(Clone, Debug, PartialEq, Routable)]
    #[rustfmt::skip]
    pub enum Route {
        #[route("/login")]
        Login {},
        // First-run wizard: public like /login. Offers setup only while core-api
        // reports zero accounts (`GET /auth/setup-status`).
        #[route("/setup")]
        Setup {},
        #[layout(RequireAuth)]
            #[route("/")]
            Leaderboard {},
            #[route("/dashboard")]
            Dashboard {},
            #[route("/trading")]
            Trading {},
            // B9: the trading screen with one trade idea ready to load into the
            // ticket. The idea id lives in the URL, so a reload keeps the link.
            #[route("/trading/idea/:id")]
            TradingIdea { id: String },
            // #230: the trading screen with the ticket filled from a scanner
            // row. Everything is in the URL, so a reload keeps it; the screen
            // checks it before filling anything, and nothing is sent until the
            // operator submits.
            #[route("/trading/scan/:symbol/:side/:limit")]
            TradingScan { symbol: String, side: String, limit: String },
            // Read-only, behind `RequireAuth` like every other screen here — not
            // capability-gated the way `AdminPanic` below is: `GET /strategies`
            // and friends carry no write capability to gate.
            #[route("/factory")]
            StrategyFactory {},
            // Read-only like `/factory`: the board is display data built from
            // VENDOR symbols, not registry instruments, so it carries no write
            // capability to gate. The order path rejects every symbol on it
            // (`risk::validate`'s `UnknownInstrument`), which is what keeps a
            // discovery screen unable to place a trade.
            #[route("/scanner")]
            Scanner {},
            // Trade ideas (DECISIONS 21). Behind `RequireAuth` like the rest.
            // Analyze and Dismiss change an IDEA, never the account; core-api
            // admits them from human sessions only and is the real gate.
            #[route("/ideas")]
            Ideas {},
            // Read-only net worth (DECISIONS 18). core-api admits human
            // sessions only and is the real gate.
            #[route("/net-worth")]
            NetWorth {},
            // Platform health (gap #46): core-api's fan-out of every service's
            // /readyz; human sessions only at core-api.
            #[route("/system")]
            SystemHealth {},
            // The index watch (DECISIONS 44): read-only news, trends and
            // events for the SOXL desk's underlying stocks.
            #[route("/watch")]
            Watch {},
            // One stock from the watch: its row, fundamentals, earnings,
            // events and news (operator 2026-12-16). Read-only like /watch.
            #[route("/watch/:symbol")]
            WatchSymbol { symbol: String },
            #[route("/ideas/:id")]
            IdeaDetail { id: String },
            // Detail screen for one strategy id — Task 4. Must be declared
            // after the static `/factory` route above: dioxus-router segments
            // by matching a whole path, and `/factory` itself never matches
            // `/factory/:id` (an extra segment), so ordering between the two
            // is not load-bearing here, but keeping the static route first
            // mirrors the React reference's own route table order
            // (`web/src/App.tsx` — `web/` was deleted in SP5; last state at
            // commit `be6220a`).
            #[route("/factory/:id")]
            StrategyDetail { id: String },
            // Admin-only: `AdminPanic` itself fails closed on `admin_available`
            // from `GET /capabilities` (absent or errored -> no access), the
            // same posture `NavHeader` uses to decide whether to show the nav
            // entry below. `RequireAuth` only proves a session exists; it says
            // nothing about role, so the route-level check inside `AdminPanic`
            // is load-bearing, not a redundant belt-and-suspenders check.
            #[route("/admin/panic")]
            AdminPanic {},
    }
}

/// The browser tab's title for a route: the page, then the app. Every
/// protected page gets one from `RouteTitle` (2026-12-16: the tab read
/// dioxus's default `dioxus | ⛺`).
pub fn page_title(route: &Route) -> String {
    let page = match route {
        Route::Login {} => "Sign in".to_string(),
        Route::Setup {} => "Setup".to_string(),
        Route::Leaderboard {} => "Leaderboard".to_string(),
        Route::Dashboard {} => "Dashboard".to_string(),
        Route::Trading {} | Route::TradingIdea { .. } | Route::TradingScan { .. } => {
            "Trading".to_string()
        }
        Route::StrategyFactory {} => "Factory".to_string(),
        Route::StrategyDetail { id } => format!("Strategy {id}"),
        Route::Scanner {} => "Scanner".to_string(),
        Route::Ideas {} => "Ideas".to_string(),
        Route::IdeaDetail { .. } => "Idea".to_string(),
        Route::NetWorth {} => "Net worth".to_string(),
        Route::SystemHealth {} => "System".to_string(),
        Route::Watch {} => "Index Watch".to_string(),
        Route::WatchSymbol { symbol } => format!("{} · Index Watch", symbol.to_ascii_uppercase()),
        Route::AdminPanic {} => "Kill switch".to_string(),
    };
    format!("{page} · Capybara")
}

/// Sets the tab's title from the current route; render it inside the router.
#[component]
pub fn RouteTitle() -> Element {
    let route = use_route::<Route>();
    rsx! {
        document::Title { {page_title(&route)} }
    }
}

/// IBM Plex, served by web-ui itself (latin subset, OFL; licence beside the
/// files). Not from Google Fonts: a third-party stylesheet on every page,
/// login and the kill switch included, sent the operator's IP and this
/// host's origin to Google and ran with no integrity check (security review,
/// 2026-10-08).
const FONTS: [(&str, u16, Asset); 8] = [
    (
        "IBM Plex Sans",
        400,
        asset!("/assets/fonts/ibm-plex-sans-latin-400-normal.woff2"),
    ),
    (
        "IBM Plex Sans",
        500,
        asset!("/assets/fonts/ibm-plex-sans-latin-500-normal.woff2"),
    ),
    (
        "IBM Plex Sans",
        600,
        asset!("/assets/fonts/ibm-plex-sans-latin-600-normal.woff2"),
    ),
    (
        "IBM Plex Sans",
        700,
        asset!("/assets/fonts/ibm-plex-sans-latin-700-normal.woff2"),
    ),
    (
        "IBM Plex Mono",
        400,
        asset!("/assets/fonts/ibm-plex-mono-latin-400-normal.woff2"),
    ),
    (
        "IBM Plex Mono",
        500,
        asset!("/assets/fonts/ibm-plex-mono-latin-500-normal.woff2"),
    ),
    (
        "IBM Plex Mono",
        600,
        asset!("/assets/fonts/ibm-plex-mono-latin-600-normal.woff2"),
    ),
    (
        "IBM Plex Mono",
        700,
        asset!("/assets/fonts/ibm-plex-mono-latin-700-normal.woff2"),
    ),
];

/// One `@font-face` per entry in [`FONTS`].
fn font_faces() -> String {
    FONTS
        .iter()
        .map(|(family, weight, file)| {
            format!(
                "@font-face{{font-family:\"{family}\";font-style:normal;font-weight:{weight};font-display:swap;src:url(\"{file}\") format(\"woff2\");}}"
            )
        })
        .collect()
}

#[component]
pub fn App() -> Element {
    rsx! {
        document::Style { {font_faces()} }
        document::Stylesheet { href: asset!("/assets/tailwind.css") }
        Router::<Route> {}
    }
}
