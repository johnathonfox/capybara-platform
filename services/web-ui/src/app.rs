use dioxus::prelude::*;

use crate::auth::RequireAuth;
use crate::screens::admin_panic::AdminPanic;
use crate::screens::dashboard::Dashboard;
use crate::screens::factory::StrategyFactory;
use crate::screens::leaderboard::Leaderboard;
use crate::screens::login::Login;
use crate::screens::trading::Trading;

#[derive(Clone, Debug, PartialEq, Routable)]
#[rustfmt::skip]
pub enum Route {
    #[route("/login")]
    Login {},
    #[layout(RequireAuth)]
        #[route("/")]
        Leaderboard {},
        #[route("/dashboard")]
        Dashboard {},
        #[route("/trading")]
        Trading {},
        // Read-only, behind `RequireAuth` like every other screen here — not
        // capability-gated the way `AdminPanic` below is: `GET /strategies`
        // and friends carry no write capability to gate.
        #[route("/factory")]
        StrategyFactory {},
        // Admin-only: `AdminPanic` itself fails closed on `admin_available`
        // from `GET /capabilities` (absent or errored -> no access), the
        // same posture `NavHeader` uses to decide whether to show the nav
        // entry below. `RequireAuth` only proves a session exists; it says
        // nothing about role, so the route-level check inside `AdminPanic`
        // is load-bearing, not a redundant belt-and-suspenders check.
        #[route("/admin/panic")]
        AdminPanic {},
}

#[component]
pub fn App() -> Element {
    rsx! {
        document::Stylesheet { href: asset!("/assets/tailwind.css") }
        Router::<Route> {}
    }
}
