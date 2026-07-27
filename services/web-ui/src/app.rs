use dioxus::prelude::*;

use crate::auth::RequireAuth;
use crate::components::chart::{candle_from_strings, Candle, CandleChart};
use crate::screens::leaderboard::Leaderboard;
use crate::screens::login::Login;

/// Scratch chart-render demo data (Task 1 spike). Replaced by the real
/// Dashboard mount in Task 5; exists only to exercise `CandleChart` (and its
/// `candle_from_strings` decimal-string boundary, matching how real quote
/// data will arrive) in both the server and wasm32 builds. Literals are
/// known-valid, so the `expect` here can never actually fire.
fn demo_candles() -> Vec<Candle> {
    let raw: [(i64, &str, &str, &str, &str); 5] = [
        (
            1_753_500_000_000_000_000,
            "100.00",
            "102.50",
            "99.00",
            "101.80",
        ),
        (
            1_753_500_060_000_000_000,
            "101.80",
            "103.00",
            "101.00",
            "102.40",
        ),
        (
            1_753_500_120_000_000_000,
            "102.40",
            "102.90",
            "100.50",
            "101.00",
        ),
        (
            1_753_500_180_000_000_000,
            "101.00",
            "101.50",
            "98.70",
            "99.20",
        ),
        (
            1_753_500_240_000_000_000,
            "99.20",
            "100.80",
            "99.00",
            "100.60",
        ),
    ];

    raw.into_iter()
        .map(|(ts_ns, open, high, low, close)| {
            candle_from_strings(ts_ns, open, high, low, close)
                .expect("demo literals are valid decimals")
        })
        .collect()
}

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
        // Scratch mount (Task 1 spike): proves CandleChart renders in both
        // builds. Task 5 replaces this with the real Dashboard route.
        div { class: "p-4", CandleChart { candles: demo_candles() } }
        Router::<Route> {}
    }
}
