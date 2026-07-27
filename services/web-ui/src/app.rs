use dioxus::prelude::*;

use crate::auth::RequireAuth;
use crate::components::StyledDemoButton;
use crate::screens::login::Login;

#[derive(Clone, Debug, PartialEq, Routable)]
#[rustfmt::skip]
pub enum Route {
    #[route("/login")]
    Login {},
    #[layout(RequireAuth)]
        #[route("/")]
        Leaderboard {},
}

#[component]
pub fn App() -> Element {
    rsx! {
        document::Stylesheet { href: asset!("/assets/tailwind.css") }
        Router::<Route> {}
    }
}

/// Placeholder home/leaderboard screen, behind `RequireAuth`. Task 5 replaces
/// this body with the real leaderboard table.
#[component]
fn Leaderboard() -> Element {
    rsx! {
        div { id: "app-root",
            h1 { "Capybara" }
            p { "web-ui is alive" }
            StyledDemoButton {}
        }
    }
}
