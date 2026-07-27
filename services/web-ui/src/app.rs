use dioxus::prelude::*;

use crate::auth::RequireAuth;
use crate::screens::dashboard::Dashboard;
use crate::screens::leaderboard::Leaderboard;
use crate::screens::login::Login;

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
}

#[component]
pub fn App() -> Element {
    rsx! {
        document::Stylesheet { href: asset!("/assets/tailwind.css") }
        Router::<Route> {}
    }
}
